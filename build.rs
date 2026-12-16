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
    // Explorer picks the group icon with the numerically lowest ID, and
    // RelaunchIconResource names it as ",-1". set_icon's default changed from
    // 1 to 32512 and back across 0.1.x releases, so pin it explicitly.
    res.set_icon_with_id("assets/o2mania-rs.ico", "1");
    res.compile()
        .expect("failed to embed assets/o2mania-rs.ico into the Windows binary");
}
