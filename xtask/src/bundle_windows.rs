//! Flat bundle assembly for Windows (`target/bundle/orbit-browser/`).

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{bail, Context};

use crate::{AGENT_CLI, EXECUTABLE, HELPER};

const REQUIRED_CEF_FILES: &[&str] = &[
    "libcef.dll",
    "chrome_elf.dll",
    "d3dcompiler_47.dll",
    "vk_swiftshader.dll",
    "vk_swiftshader_icd.json",
    "icudtl.dat",
    "v8_context_snapshot.bin",
];

const OPTIONAL_CEF_FILES: &[&str] = &[
    "libEGL.dll",
    "libGLESv2.dll",
    "dxcompiler.dll",
    "dxil.dll",
    "vulkan-1.dll",
];

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn assemble(release: bool, no_build: bool, target: &Path) -> anyhow::Result<PathBuf> {
    if no_build && release {
        bail!("--no-build is only supported for the dev profile");
    }

    let binaries_dir = target.join(if release { "release" } else { "debug" });
    if no_build {
        ensure_binaries_exist(&binaries_dir)?;
    } else {
        build_binaries(release)?;
    }

    let cef_dir = cef_dir().context(
        "could not locate CEF distribution (set CEF_PATH or ensure cef-dll-sys downloaded CEF)",
    )?;
    let out_dir = target
        .join(if release { "release-bundle" } else { "bundle" })
        .join(EXECUTABLE);

    assemble_flat_bundle(&binaries_dir, &cef_dir, &out_dir)
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn cef_dir() -> Option<PathBuf> {
    cef::sys::get_cef_dir().or_else(|| {
        std::env::var_os("CEF_PATH")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
    })
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn exe_name(bin: &str) -> String {
    format!("{bin}.exe")
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn ensure_binaries_exist(binaries_dir: &Path) -> anyhow::Result<()> {
    for bin in [EXECUTABLE, HELPER, AGENT_CLI] {
        let path = binaries_dir.join(exe_name(bin));
        if !path.is_file() {
            bail!(
                "missing pre-built binary {}; run `cargo build --workspace --bins` first",
                path.display()
            );
        }
    }
    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn build_binaries(release: bool) -> anyhow::Result<()> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command.current_dir(crate::workspace_root()).arg("build");
    if release {
        command.args(["--release", "--locked"]);
    }
    command.args(["--bin", EXECUTABLE, "--bin", HELPER, "--bin", AGENT_CLI]);
    let status = command.status().context("could not start cargo")?;
    anyhow::ensure!(status.success(), "cargo build failed");
    Ok(())
}

/// Assembles a flat Windows CEF + Orbit bundle in `out_dir`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn assemble_flat_bundle(
    binaries_dir: &Path,
    cef_dir: &Path,
    out_dir: &Path,
) -> anyhow::Result<PathBuf> {
    remove_dir_if_present(out_dir)?;
    fs::create_dir_all(out_dir)
        .with_context(|| format!("could not create {}", out_dir.display()))?;

    let bin_src = if cef_dir.join("Release").is_dir() && !cef_dir.join("libcef.dll").is_file() {
        cef_dir.join("Release")
    } else {
        cef_dir.to_path_buf()
    };
    let res_src = if cef_dir.join("Resources").is_dir() && !cef_dir.join("icudtl.dat").is_file() {
        cef_dir.join("Resources")
    } else {
        cef_dir.to_path_buf()
    };

    for name in REQUIRED_CEF_FILES {
        let src = if bin_src.join(name).is_file() {
            bin_src.join(name)
        } else {
            res_src.join(name)
        };
        if !src.is_file() {
            bail!("missing required CEF file {}", src.display());
        }
        let dst = out_dir.join(name);
        fs::copy(&src, &dst)
            .with_context(|| format!("could not copy {} to {}", src.display(), dst.display()))?;
    }

    for name in OPTIONAL_CEF_FILES {
        let src = if bin_src.join(name).is_file() {
            bin_src.join(name)
        } else {
            res_src.join(name)
        };
        if src.is_file() {
            let dst = out_dir.join(name);
            fs::copy(&src, &dst).with_context(|| {
                format!("could not copy {} to {}", src.display(), dst.display())
            })?;
        }
    }

    copy_pak_files(&res_src, out_dir)?;
    copy_dir_recursive(&res_src.join("locales"), &out_dir.join("locales"))?;

    for bin in [EXECUTABLE, HELPER, AGENT_CLI] {
        let file = exe_name(bin);
        let src = binaries_dir.join(&file);
        if !src.is_file() {
            bail!("missing binary {}", src.display());
        }
        let dst = out_dir.join(&file);
        fs::copy(&src, &dst)
            .with_context(|| format!("could not copy {} to {}", src.display(), dst.display()))?;
    }

    Ok(out_dir.to_path_buf())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn copy_pak_files(src_dir: &Path, out_dir: &Path) -> anyhow::Result<()> {
    let mut found = false;
    for entry in
        fs::read_dir(src_dir).with_context(|| format!("could not read {}", src_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("pak") {
            let dst = out_dir.join(entry.file_name());
            fs::copy(&path, &dst).with_context(|| {
                format!("could not copy {} to {}", path.display(), dst.display())
            })?;
            found = true;
        }
    }
    if !found {
        bail!("no *.pak files found in {}", src_dir.display());
    }
    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn copy_dir_recursive(src: &Path, dst: &Path) -> anyhow::Result<()> {
    if !src.is_dir() {
        bail!("missing required CEF directory {}", src.display());
    }
    fs::create_dir_all(dst).with_context(|| format!("could not create {}", dst.display()))?;
    for entry in fs::read_dir(src).with_context(|| format!("could not read {}", src.display()))? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to).with_context(|| {
                format!("could not copy {} to {}", from.display(), to.display())
            })?;
        }
    }
    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn remove_dir_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn seed_synthetic_cef(cef_dir: &Path) {
        for name in REQUIRED_CEF_FILES {
            write_file(&cef_dir.join(name), format!("cef:{name}").as_bytes());
        }
        write_file(&cef_dir.join("resources.pak"), b"pak-main");
        write_file(&cef_dir.join("chrome_100_percent.pak"), b"pak-100");
        write_file(&cef_dir.join("locales/en-US.pak"), b"locale-en-us");
    }

    fn seed_synthetic_binaries(bin_dir: &Path) {
        for name in [EXECUTABLE, HELPER, AGENT_CLI] {
            write_file(
                &bin_dir.join(exe_name(name)),
                format!("exe:{name}").as_bytes(),
            );
        }
    }

    #[test]
    fn assemble_flat_bundle_copies_exes_cef_dlls_and_locales() {
        let root = crate::test_dir("windows_flat_bundle_full");
        let bin_dir = root.join("bin");
        let cef_dir = root.join("cef");
        let out_dir = root.join("bundle/orbit-browser");

        seed_synthetic_binaries(&bin_dir);
        seed_synthetic_cef(&cef_dir);

        let result = assemble_flat_bundle(&bin_dir, &cef_dir, &out_dir).unwrap();
        assert_eq!(result, out_dir);

        for name in REQUIRED_CEF_FILES {
            assert_eq!(
                fs::read_to_string(out_dir.join(name)).unwrap(),
                format!("cef:{name}")
            );
        }
        assert_eq!(
            fs::read(out_dir.join("resources.pak")).unwrap(),
            b"pak-main"
        );
        assert_eq!(
            fs::read(out_dir.join("chrome_100_percent.pak")).unwrap(),
            b"pak-100"
        );
        assert_eq!(
            fs::read(out_dir.join("locales/en-US.pak")).unwrap(),
            b"locale-en-us"
        );

        for bin in [EXECUTABLE, HELPER, AGENT_CLI] {
            let file = exe_name(bin);
            assert_eq!(
                fs::read_to_string(out_dir.join(&file)).unwrap(),
                format!("exe:{bin}")
            );
        }
    }

    #[test]
    fn assemble_flat_bundle_errors_when_required_cef_dll_is_missing() {
        let root = crate::test_dir("windows_flat_bundle_missing_dll");
        let bin_dir = root.join("bin");
        let cef_dir = root.join("cef");
        let out_dir = root.join("bundle/orbit-browser");

        seed_synthetic_binaries(&bin_dir);
        seed_synthetic_cef(&cef_dir);
        fs::remove_file(cef_dir.join("libcef.dll")).unwrap();

        let err = assemble_flat_bundle(&bin_dir, &cef_dir, &out_dir)
            .unwrap_err()
            .to_string();
        assert!(err.contains("libcef.dll"), "unexpected error: {err}");
    }
}
