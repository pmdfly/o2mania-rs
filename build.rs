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
    // Explorer / the taskbar shell picks the group icon with the numerically
    // lowest ID; main.rs loads that same resource with Icon::from_resource(1,
    // Some(SM_CXICON)) and points RelaunchIconResource at it as "<exe>,-1".
    // set_icon's default ID drifted across 0.1.x releases, so pin it.
    res.set_icon_with_id("assets/o2mania-rs.ico", "1");
    res.set("ProductName", "o2mania-rs")
        .set("FileDescription", "o2mania-rs")
        .set("OriginalFilename", "o2mania-rs.exe");
    res.compile()
        .expect("failed to embed assets/o2mania-rs.ico into the Windows binary");
}
