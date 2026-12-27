//! Defaults only: explicit CLI paths are resolved by the commands that take them.
use anyhow::{Context, Result, ensure};
use directories::BaseDirs;
use std::path::PathBuf;

fn base() -> Result<BaseDirs> {
    BaseDirs::new().context("cannot locate user directories; specify an explicit path")
}

fn absolute(path: PathBuf) -> Result<PathBuf> {
    ensure!(
        path.is_absolute(),
        "no absolute default path; specify an explicit path"
    );
    Ok(path)
}

pub fn workspace() -> Result<PathBuf> {
    absolute(base()?.data_local_dir().join("meowlights/workspace"))
}

pub fn config() -> Result<PathBuf> {
    absolute(base()?.config_dir().join("meowlights/meowlights.yaml"))
}

pub fn state() -> Result<PathBuf> {
    if let Some(root) = meowlights_twinkly::data_root()? {
        return Ok(root.join("state"));
    }
    let base = base()?;
    absolute(
        base.state_dir()
            .unwrap_or_else(|| base.data_local_dir())
            .join("meowlights/server"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_defaults_and_state_override() -> Result<()> {
        const MODE: &str = "MEOWL_DATA_TEST_MODE";
        const ENV: &str = "MEOWLIGHTS_DATA_DIR";
        let root = std::env::temp_dir().join("meowlights-test-data");
        if let Ok(mode) = std::env::var(MODE) {
            let workspace = workspace()?;
            let config = config()?;
            assert!(workspace.is_absolute() && config.is_absolute());
            assert!(workspace.ends_with("meowlights/workspace"));
            assert!(config.ends_with("meowlights/meowlights.yaml"));
            match mode.as_str() {
                "default" => {
                    let state = state()?;
                    assert!(state.is_absolute() && state.ends_with("meowlights/server"));
                    assert_ne!(workspace, state);
                }
                "absolute" => assert_eq!(state()?, root.join("state")),
                "empty" | "relative" => assert!(state().unwrap_err().to_string().contains(ENV)),
                _ => panic!("unknown test case {mode}"),
            }
            return Ok(());
        }
        // Isolate environment changes from concurrent tests.
        for (mode, value) in [
            ("default", None),
            ("absolute", Some(root)),
            ("empty", Some(PathBuf::new())),
            ("relative", Some(PathBuf::from("relative"))),
        ] {
            let mut child = std::process::Command::new(std::env::current_exe()?);
            child
                .args([
                    "--exact",
                    "paths::tests::platform_defaults_and_state_override",
                ])
                .env(MODE, mode);
            match value {
                Some(value) => child.env(ENV, value),
                None => child.env_remove(ENV),
            };
            let output = child.output()?;
            assert!(
                output.status.success(),
                "{mode}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
        Ok(())
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn xdg_absolute_overrides_and_relative_fallbacks() -> Result<()> {
        const MODE: &str = "MEOWL_XDG_TEST_MODE";
        // A subprocess gives this test its own environment without racing Rust
        // tests on other threads. Neither case creates anything on disk.
        if let Some(mode) = std::env::var_os(MODE) {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap());
            let (data, state_dir, config_dir) = if mode == "absolute" {
                (home.join("data"), home.join("state"), home.join("config"))
            } else {
                (
                    home.join(".local/share"),
                    home.join(".local/state"),
                    home.join(".config"),
                )
            };
            assert_eq!(workspace()?, data.join("meowlights/workspace"));
            assert_eq!(state()?, state_dir.join("meowlights/server"));
            assert_eq!(config()?, config_dir.join("meowlights/meowlights.yaml"));
            return Ok(());
        }
        let home = std::env::temp_dir().join("meowlights-test-home");
        for (mode, data, state, config) in [
            (
                "absolute",
                home.join("data"),
                home.join("state"),
                home.join("config"),
            ),
            (
                "relative",
                PathBuf::from("relative"),
                PathBuf::new(),
                PathBuf::from("relative"),
            ),
        ] {
            let child = std::process::Command::new(std::env::current_exe()?)
                .arg("xdg_absolute_overrides_and_relative_fallbacks")
                .env(MODE, mode)
                .env_remove("MEOWLIGHTS_DATA_DIR")
                .env("HOME", &home)
                .env("XDG_DATA_HOME", data)
                .env("XDG_STATE_HOME", state)
                .env("XDG_CONFIG_HOME", config)
                .output()?;
            assert!(
                child.status.success(),
                "{}",
                String::from_utf8_lossy(&child.stdout)
            );
        }
        Ok(())
    }
}
