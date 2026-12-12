fn main() {
    for path in [
        "tools/windows.rc",
        "tools/windows.manifest",
        "tools/superflow.ico",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    if std::env::var_os("CARGO_FEATURE_DESKTOP").is_none() {
        return;
    }
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            // The X11 keyboard backend loads its own dependent libraries.
            // Use a transitive RPATH so all three libraries can stay together.
            println!(
                "cargo:rustc-link-arg-bin=superflow-rust=-Wl,--disable-new-dtags,-rpath,$ORIGIN/lib"
            );
            return;
        }
        Ok("windows") => {}
        _ => return,
    }
    let numbers = concat!(
        env!("CARGO_PKG_VERSION_MAJOR"),
        ",",
        env!("CARGO_PKG_VERSION_MINOR"),
        ",",
        env!("CARGO_PKG_VERSION_PATCH"),
        ",0"
    );
    let resource = include_str!("tools/windows.rc")
        .replace("@VERSION_NUMBERS@", numbers)
        .replace("@VERSION@", env!("CARGO_PKG_VERSION"));
    let file =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("build output directory"))
            .join("superflow.rc");
    std::fs::write(&file, resource).expect("write Windows resources");
    embed_resource::compile_for(file, ["superflow-rust"], embed_resource::NONE)
        .manifest_required()
        .expect("embed the Windows icon and application manifest");
}
