//! Embeds the application icon in the Windows executable, so that Explorer,
//! the Start Menu shortcut and the taskbar show it. Other platforms need no
//! resource: Linux uses the desktop entry's icon, and the window icon comes
//! from `overlay.slint`.

const ICON: &str = "assets/screen-ruler.ico";

fn main() -> std::io::Result<()> {
    // Without this, Cargo reruns the script on any change in the package.
    println!("cargo:rerun-if-changed={ICON}");

    // The script runs on the host, so `cfg(windows)` describes the host:
    // only Cargo's environment knows the target.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_icon()?;
    }
    Ok(())
}

/// Compiles the icon into a resource and links it into the executable. It
/// also names the program "Screen Ruler" in the version information, which
/// Windows shows as the application name (Task Manager, "Open with"); the
/// default would be the package name, `ruler-app`.
#[cfg(windows)]
fn embed_icon() -> std::io::Result<()> {
    winresource::WindowsResource::new()
        .set_icon(ICON)
        .set("FileDescription", "Screen Ruler")
        .set("ProductName", "Screen Ruler")
        .compile()
}

/// `winresource` is a build dependency of Windows hosts only, and the
/// resource compiler it needs to cross-compile (MinGW `windres`) is rarely
/// installed: a cross-compiled executable goes without the icon, and says so.
#[cfg(not(windows))]
fn embed_icon() -> std::io::Result<()> {
    println!("cargo:warning=cross-compiling for Windows: the executable has no icon");
    Ok(())
}
