//! Embeds assets/o2mania-rs.ico as the ICON resource of the Windows binary.

fn main() {
    println!("cargo:rerun-if-changed=assets/o2mania-rs.ico");

    // Only the Windows GUI binary needs the icon. Keeping the headless test
    // and ojninfo builds out of this branch means they never need the Windows
    // SDK resource compiler (rc.exe).
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows"
        || std::env::var_os("CARGO_FEATURE_GAME").is_none()
    {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/o2mania-rs.ico");
    res.compile()
        .expect("failed to embed assets/o2mania-rs.ico into the Windows binary");
}
