use anyhow::{Context, Result, ensure};
use meowlights_core::{Layout, Renderer};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::tempdir;

pub fn create(path: &Path, lang: super::Language) -> Result<PathBuf> {
    ensure!(
        path.extension().is_none(),
        "give a path without a filename suffix"
    );
    let (ext, template): (&str, &[u8]) = match lang {
        super::Language::Rust => ("rs", include_bytes!("../templates/wave.rs")),
        super::Language::Lua => ("lua", include_bytes!("../templates/wave.lua")),
    };
    let target = path.with_extension(ext);
    super::save(&target, template)?;
    Ok(target)
}
fn compile(src: &Path, output: &Path, name: &str, sdk: Option<&Path>) -> Result<()> {
    let mut cmd = Command::new("rustc");
    cmd.args([
        "--edition=2024",
        "--target=wasm32-unknown-unknown",
        "-Copt-level=3",
        "-Cpanic=abort",
        "-Cstrip=symbols",
        "--crate-name",
        name,
    ]);
    if let Some(file) = sdk {
        let mut arg = std::ffi::OsString::from("meowlights=");
        arg.push(file);
        cmd.args(["--crate-type=cdylib", "--extern"]).arg(arg);
    } else {
        cmd.arg("--crate-type=rlib");
    }
    let result = cmd
        .arg(src)
        .arg("-o")
        .arg(output)
        .output()
        .context("install rustc and wasm32-unknown-unknown to build effects")?;
    ensure!(
        result.status.success(),
        "rustc: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}
pub fn build(source: &Path, out: &Path, transition: bool) -> Result<Vec<u8>> {
    ensure!(
        source.extension().is_some_and(|s| s == "rs") && source.is_file(),
        "expected a Rust effect .rs"
    );
    ensure!(
        !out.try_exists()?,
        "output already exists: {}",
        out.display()
    );
    let tmp = tempdir()?;
    let dir = tmp.path();
    let sdk = dir.join("sdk.rs");
    let lib = dir.join("libmeowlights.rlib");
    let shader = transition
        && source
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(".shader.rs"));
    let wasm = dir.join(if shader {
        "effect.shader.wasm"
    } else {
        "effect.wasm"
    });
    fs::write(&sdk, include_bytes!("../../sdk/src/lib.rs"))?;
    compile(&sdk, &lib, "meowlights", None)?;
    compile(&source.canonicalize()?, &wasm, "effect", Some(&lib))?;
    let code = super::bounded(&wasm)?;
    let map = Layout::parse(super::DEMO)?;
    if shader {
        let from = [0, 64, 96, 128].repeat(map.leds());
        let mut to = [64, 128, 96, 0].repeat(map.leds());
        meowlights_core::Shader::open(&map, &wasm, &code)?.blend(0.5, &from, &mut to)?;
    } else if transition {
        meowlights_core::arrival(&map, &code)?;
    } else {
        Renderer::new(&map, &code)?.sample(0, 42)?;
    }
    super::save(out, &code)?;
    Ok(code)
}
