fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint build failed");
    // App icon for the .exe, shortcuts and the tray (resource id 1).
    embed_resource::compile("assets/app.rc", embed_resource::NONE)
        .manifest_required()
        .expect("icon resource failed");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rerun-if-changed=assets/icon_off.ico");
}
