use std::path::PathBuf;

fn main() {
    let win_msvc = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");

    // `history` — команда страницы reportaproblem.apple.com (remote-capability `history`):
    // отдельный плагин, чтобы у команд приложения не появился ACL-манифест.
    let mut attrs = tauri_build::Attributes::new().plugin(
        "history",
        tauri_build::InlinedPlugin::new().commands(&["items"]),
    );
    if win_msvc {
        // Cargo embeds manifests from `rustc-link-arg-bins` only into binaries, not `--lib` tests.
        // Disable `tauri-build` manifest resource and pass `/MANIFEST:EMBED` to all MSVC targets so
        // Windows `cargo test` binaries receive Common Controls v6 needed by `rfd` / `tauri::test`.
        attrs =
            attrs.windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest());
    }

    tauri_build::try_build(attrs).expect("failed to run tauri-build");

    if win_msvc {
        let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("windows-app-manifest.xml");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    }
}
