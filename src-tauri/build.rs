fn main() {
    println!("cargo:rerun-if-changed=../assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Match macOS/Linux 8 MiB main-thread stack reserve (4 KiB initial commit = zero extra RAM)
        // so Windows builds under panic="unwind" never hit the 1 MiB default stack ceiling.
        match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
            Ok("msvc") => println!("cargo:rustc-link-arg-bin=helm=/STACK:8388608"),
            Ok("gnu") => println!("cargo:rustc-link-arg-bin=helm=-Wl,--stack,8388608"),
            _ => {}
        }
    }
    let icon_path = std::env::var_os("OUT_DIR")
        .map(std::path::PathBuf::from)
        .map(|out| out.join("icon.ico"))
        .and_then(|staged| {
            std::fs::copy("../assets/icon.ico", &staged)
                .ok()
                .map(|_| staged)
        })
        .unwrap_or_else(|| std::path::PathBuf::from("../assets/icon.ico"));
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(
        tauri_build::WindowsAttributes::new().window_icon_path(icon_path),
    ))
    .unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
}
