//! screen-ruler application entry point.
//!
//! Captures every monitor, then covers each one with a borderless fullscreen
//! overlay window showing its frozen screenshot, and hands them to [`app`],
//! which draws the measurement on top.

// On Windows, a GUI program: a console program launched from a shortcut opens
// a console window, which lingers under the overlay and into the capture.
#![cfg_attr(windows, windows_subsystem = "windows")]

slint::slint! {
    export { AnnotationMark, Dial, MarkKind, Overlay, Rays } from "ui/overlay.slint";
}

mod analysis;
mod app;
mod cli;
mod export;
mod input;
mod placement;
mod surface;

use std::process::ExitCode;

use cli::{Options, Parsed};
use ruler_core::capture::{self, CapturedMonitor};
use ruler_core::state::RulerState;
use slint::winit_030::winit::window::Fullscreen;
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};
use surface::Surface;

/// The application id. A Wayland compositor matches the open overlay to the
/// desktop entry of that name to show its icon and name, and the install
/// scripts name the binary, the desktop entry, the icon and the screenshot
/// permission after it. Nothing ties these together at run time, so the tests
/// below fail when one of them drifts from this value.
const APP_ID: &str = "screen-ruler";

fn main() -> ExitCode {
    attach_parent_console();
    let options = match cli::parse(std::env::args().skip(1)) {
        Parsed::Run(options) => options,
        Parsed::Help => {
            print!("{}", cli::usage());
            return ExitCode::SUCCESS;
        }
        Parsed::Version => {
            println!("screen-ruler {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Parsed::Error(message) => {
            eprintln!("screen-ruler: {message}\nTry 'screen-ruler --help' for usage.");
            return ExitCode::from(2);
        }
    };

    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("screen-ruler: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Started from a terminal, a GUI program has no console of its own, so
/// `--help`, `--version` and errors would print nowhere. Attach to the
/// terminal's console when there is one; from a shortcut there is none and
/// this does nothing. The terminal doesn't wait for a GUI program, so output
/// can land after its next prompt.
#[cfg(windows)]
fn attach_parent_console() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    // SAFETY: AttachConsole takes a plain integer and only fails, harmlessly,
    // when there is no parent console or one is already attached.
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(windows))]
fn attach_parent_console() {}

fn run(options: &Options) -> Result<(), String> {
    // Placement goes through winit, so make sure that is the backend in use.
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .select()
        .map_err(|e| format!("cannot start the winit backend: {e}"))?;
    slint::set_xdg_app_id(APP_ID).map_err(|e| format!("cannot set the application id: {e}"))?;

    // `--delay` lets what is moving on screen settle before the one screenshot
    // the session measures: the closing animation of the launcher that started
    // the app, or a menu the user opened to measure. Nothing is on screen yet,
    // so a plain sleep is enough.
    std::thread::sleep(options.delay);

    // Capture before any window exists, so the overlays are not in the shot.
    let monitors =
        capture::capture_all().map_err(|e| format!("{e}\n{}", capture::permission_hint()))?;

    let windows = monitors
        .iter()
        .enumerate()
        .map(|(index, monitor)| open_overlay(monitor, index == 0))
        .collect::<Result<Vec<_>, _>>()?;
    let surfaces = monitors
        .into_iter()
        .enumerate()
        .map(|(index, m)| Surface::new(index, m.geometry, m.image))
        .collect();

    let state = RulerState::new(options.sensitivity, options.debug_edges);
    let app = app::App::start(state, surfaces, windows, options.thresholds);

    slint::run_event_loop().map_err(|e| e.to_string())?;
    drop(app);
    Ok(())
}

/// Opens one overlay and pins it, borderless fullscreen, to the output
/// `monitor` was captured from. `focus` asks for keyboard focus too: an
/// overlay that never receives keys could not be quit.
fn open_overlay(monitor: &CapturedMonitor, focus: bool) -> Result<Overlay, String> {
    let overlay = Overlay::new().map_err(|e| e.to_string())?;

    let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        monitor.image.as_raw(),
        monitor.image.width(),
        monitor.image.height(),
    );
    overlay.set_backdrop(Image::from_rgba8(pixels));
    overlay.show().map_err(|e| e.to_string())?;

    // The winit window only exists once the event loop is running, so the
    // placement waits for it rather than racing it.
    let window = overlay.as_weak();
    let geometry = monitor.geometry.clone();
    slint::spawn_local(async move {
        let Some(overlay) = window.upgrade() else {
            return;
        };
        match overlay.window().winit_window().await {
            Ok(winit_window) => {
                place(&winit_window, &geometry);
                if focus {
                    winit_window.focus_window();
                }
            }
            Err(e) => eprintln!("screen-ruler: {}: no native window: {e}", geometry.name),
        }
    })
    .map_err(|e| e.to_string())?;

    Ok(overlay)
}

/// Makes `window` borderless fullscreen on the output matching `geometry`.
fn place(
    window: &slint::winit_030::winit::window::Window,
    geometry: &ruler_core::geometry::MonitorGeometry,
) {
    let monitors: Vec<_> = window.available_monitors().collect();
    let candidates: Vec<_> = monitors
        .iter()
        .map(|m| placement::Candidate {
            name: m.name(),
            position: (m.position().x, m.position().y),
        })
        .collect();

    let target = placement::pick(geometry, &candidates).map(|i| monitors[i].clone());
    if target.is_none() {
        // Fullscreen on whichever output the window landed on beats a
        // floating window, but the overlay may now cover the wrong screen.
        eprintln!(
            "screen-ruler: {}: no matching output among {:?}",
            geometry.name, candidates
        );
    }
    window.set_fullscreen(Some(Fullscreen::Borderless(target)));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The README, read at build time so that a drift fails `cargo test`.
    const README: &str = include_str!("../../../README.md");
    const INSTALL_LINUX: &str = include_str!("../../../install-linux.sh");
    const INSTALL_WINDOWS: &str = include_str!("../../../install-windows.ps1");

    #[test]
    fn the_cargo_binary_is_named_after_the_app_id() {
        assert_eq!(env!("CARGO_BIN_NAME"), APP_ID);
    }

    #[test]
    fn install_linux_sets_its_app_id_to_the_app_id() {
        let value = INSTALL_LINUX
            .lines()
            .find_map(|line| line.strip_prefix("APP_ID="))
            .expect("install-linux.sh assigns APP_ID");
        assert_eq!(value, format!("\"{APP_ID}\""));
    }

    #[test]
    fn install_windows_sets_its_app_id_to_the_app_id() {
        // The assignment is aligned with its neighbours: `$AppId   = '...'`.
        let value = INSTALL_WINDOWS
            .lines()
            .find_map(|line| line.strip_prefix("$AppId")?.trim_start().strip_prefix('='))
            .expect("install-windows.ps1 assigns $AppId");
        assert_eq!(value.trim(), format!("'{APP_ID}'"));
    }

    #[test]
    fn the_icon_asset_is_named_after_the_app_id() {
        let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join(format!("{APP_ID}.svg"));
        assert!(icon.is_file(), "{} is missing", icon.display());
    }

    #[test]
    fn the_readme_permission_store_command_names_the_app_id() {
        // Normalised, so that a CRLF checkout reads the same.
        let readme = README.replace("\r\n", "\n");
        let linux = readme
            .split("\n## Global keyboard shortcut\n")
            .nth(1)
            .and_then(|section| section.split("\n### Linux\n").nth(1))
            .and_then(|rest| rest.split("\n#").next())
            .expect("the README has Global keyboard shortcut > Linux");
        let command = format!("screenshot {APP_ID} \"['no']\"");
        assert!(linux.contains(&command), "{linux}");
    }
}
