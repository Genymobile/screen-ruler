<img src="crates/ruler-app/assets/screen-ruler.svg" alt="The screen-ruler icon" width="96" align="right">

# screen-ruler

A smart, edge-detection-based screen ruler for Linux, Windows and macOS.

Move your mouse cursor over any UI element and instantly read the **width** and **height** of the space between the nearest edges — buttons, panels, windows, icons — with no clicking or dragging required.

## How it works

At launch, screen-ruler takes a one-time screenshot of every monitor and detects edges in it with a Canny edge detector that works on colour, so a step between two colours of equal brightness still counts. It then covers each monitor with a fullscreen overlay showing that screenshot. As the mouse moves, rays are cast North / South / East / West from the cursor until they hit an edge or the screen boundary, and the distances are shown next to the cursor as **W × H**.

Measurements are in logical pixels (the units UI toolkits and CSS use) and land exactly on edge boundaries, including on mixed and fractional display scales.

## Install

Download the archive for your platform from the [releases page](https://github.com/Genymobile/screen-ruler/releases):

| Platform | Archive |
|---|---|
| Linux x86_64 (glibc 2.35+, e.g. Ubuntu 22.04 or later) | `screen-ruler-<version>-linux-x86_64.tar.gz` |
| Windows x86_64 | `screen-ruler-<version>-windows-x86_64.zip` |
| macOS | no binary yet: [build from source](#build-from-source) |

Each archive contains the `screen-ruler` binary and an install script that copies it to a directory of your choice and sets up a [global keyboard shortcut](#global-keyboard-shortcut). The Linux archive also holds the icon, `screen-ruler.svg`, for the desktop entry the script installs. The binary also runs as is, without installing.

On Linux the only runtime dependency is fontconfig, which every desktop distribution ships. For copies to stay in the clipboard, also install wl-clipboard (Wayland) or xclip or xsel (X11). Without one, a copy can be lost, as soon as it is made or when screen-ruler quits, unless the desktop runs a clipboard manager. screen-ruler then prints a warning to stderr. xsel cannot copy images, so image copies on X11 need xclip.

## Build from source

Install [Rust](https://rustup.rs) (stable), then:

```bash
cargo build --release     # binary at target/release/screen-ruler
cargo run --release       # or build and run in one step
```

On Linux, building also needs the fontconfig headers (`libfontconfig1-dev` on Debian/Ubuntu, `fontconfig-devel` on Fedora).

**macOS:** this is the only way to get screen-ruler on macOS for now. It builds, but hasn't been tested there yet; you will likely need to grant the Screen Recording permission (System Settings → Privacy & Security). Reports are welcome.

## Usage

```bash
screen-ruler [--sensitivity N] [--threshold-low N --threshold-high N] [--debug-edge-overlay] [--delay MS]
```

| Option | Default | Description |
|---|---|---|
| `--sensitivity N` | 85 | Edge-detection sensitivity, 0–100. Higher finds more edges |
| `--threshold-low N` | | Lower Canny threshold, 0–255. Overrides `--sensitivity` |
| `--threshold-high N` | | Upper Canny threshold, 0–255. Overrides `--sensitivity` |
| `--debug-edge-overlay` | off | Keep the detected edge map visible |
| `--delay MS` | 0 | Wait MS milliseconds, 0–10000, before taking the screenshot, so that a closing launcher can finish, or a menu can be opened, first |
| `-h`, `--help` / `-V`, `--version` | | Show the help / the version |

**Modes** (press `1`–`6`, or use the controls panel)

| Key | Mode | |
|---|---|---|
| `1` | Crosshair | Measure to the nearest edges around the cursor |
| `2` | Drag rectangle | Drag a rectangle, snapping to edges |
| `3` | Container detection | Detect the enclosing UI container |
| `4` | Shrink-to-fit | Drag, then tighten onto the content inside |
| `5` | Color picker | Sample a colour, optionally averaged |
| `6` | Point distance | Measure between two points |

**Controls**

| Input | Action |
|---|---|
| Left click | Copy the measurement to the clipboard and quit (point distance: place A, then B) |
| Drag | Select a rectangle (modes 2 and 4), then click or press `Enter` |
| `Enter` | Copy the current selection and quit |
| `Ctrl+C` | Copy the measurement and quit |
| Mouse wheel | Adjust the active mode's control (sensitivity, snap distance, colour averaging); while a guide is being placed, the snap distance |
| `Tab` | Toggle session mode (see below) |
| `G`, or the guide button | Place a guide, in session mode, which this turns on (see below) |
| `?` or `H` | Toggle the shortcut help |
| `Esc` or `Q` | Quit |

**Session mode** (press `Tab`, or click `SESSION`)

Measurements stay on screen as annotations instead of being copied one at a time, on every monitor. A frame around the screen shows the session is on.

| Input | Action |
|---|---|
| Left click | Place the current measurement (point distance: place A, then B) |
| Drag | Place a rectangle (modes 2 and 4) |
| `Ctrl+C`, or the `MD` button | Copy all annotations as a Markdown list, then quit |
| `Ctrl+Shift+C`, or the `IMG` button | Drag a region, or click a screen, to copy it as an image with its annotations, then quit. `Esc` cancels. Needs at least one annotation |
| `G`, or the guide button | Place a guide: a dashed line across the screen, which snaps onto the nearest edge running its way, within the snap distance. It starts vertical; `G` again turns it horizontal and back. A click places it, `Esc` cancels. Placing a guide keeps the current mode |
| Hold `Shift` | Measure to guides only: crosshair rays and snapping ignore detected edges and stop only at guides, or at the screen's edge. A hint at the bottom shows while it is on |
| Right-click | Remove the annotation under the pointer: a rectangle by its outline, not its inside, a guide or a distance by its line, a crosshair or a distance's end by its point, a colour by its centre point, not across its averaging disc. Where several meet, the one placed last goes. `Ctrl+Z` puts it back |
| Hold `Ctrl` | Edit mode: the live measurement hides, the annotations show their handles, the one under the pointer is highlighted with its handle filled, and a click places nothing. Drag a handle to move it: a rectangle's side or corner, which resizes it, a distance's end, a crosshair's or a colour's point, or a guide, by its line. It snaps as when it is placed, with `Shift` for guides only, and measures again where it lands: a crosshair casts its rays, a colour samples. Releasing `Ctrl` mid-drag does not end the move; `Esc` puts it back, so does a drop that leaves a rectangle without area, and `Ctrl+C` waits for the drop. A right-click removes the highlighted annotation. A hint at the bottom shows while it is on. On macOS, `Cmd` works too |
| `Ctrl+Z` or `Z` | Undo the last change: a placed annotation goes, a removed one comes back to its place, a moved one goes back where it was |
| `Ctrl+Shift+Z` | Redo |
| `Tab`, `Esc` or `SESSION` | Leave session mode; with annotations placed, hold for a second to discard them |
| `Q` | Quit; with annotations placed, hold for a second |
| Closing the window (e.g. `Alt+F4`) | Quit; with annotations placed, hold `Alt+F4` where the system repeats it (e.g. Windows), else hold `Q` |

While you hold one of these, a bar in the prompt fills. Let go before it is full and the annotations stay.

The image is the screenshot taken at launch, with the placed annotations drawn on it. It has the screen's own pixels: a region 100 px wide on a 2x screen gives an image 200 px wide. A region can span screens: each screen gives its own part, and the gaps between screens that don't touch are transparent. At mixed scales on Wayland and macOS, the image takes the highest scale among the screens it covers, and the parts from lower-scale screens are enlarged to match. On X11 and Windows, the screens are laid out in physical pixels, so each screen's part keeps its own pixels and none is enlarged.

A guide spans the screen it is placed on, and its label gives its position in that screen's logical pixels (`x = 412`), at the bottom of a vertical guide or the right end of a horizontal one. When two labels would overlap, the label of the guide placed later is hidden; the guide stays, and so does its line in the Markdown. While you drag an image region across a guide, its label moves to the bottom or right edge of the region, so that it is in the image. A region too small to hold the label leaves it out: the label is hidden while you drag, and the image has the line only. In the Markdown list, a guide is a line such as `- Vertical guide at x = 412 px`.

A guide is an edge you placed. Crosshair rays stop at the first edge or guide they meet, and dragging a rectangle or placing a point snaps onto a guide within the snap distance as onto an edge: a vertical guide pulls x, a horizontal one y. Container detection and shrink-to-fit keep to the detected edges. Hold `Shift` to measure to guides only, for instance the distance between the two guides around the cursor; it changes nothing in container detection, shrink-to-fit and the colour picker. A measurement whose every point was taken with `Shift` held (a crosshair's click, both corners of a rectangle, both points of a distance) ends with `(guides only)` in the Markdown list, such as `- Crosshair @ (60, 30): 372 × 48 px (guides only)`.

Between two neighbouring parallel guides on a screen, a bracket in the guide colour shows the distance between them, near the guides' labels. When its distance does not fit between the two guides, it is written just outside them, and brackets that would overlap are set further in, in rows. In an image region, a bracket shows only when both its guides are in the region and it fits there: it then moves into the region; otherwise the image leaves it out. Brackets are listed after the annotations in the Markdown, such as `- 372 px between vertical guides at x = 40 and x = 412`.

When the annotations span several monitors, each Markdown line names its monitor (`on monitor 2`). Monitors are numbered from 1 by their top edge, highest first, then left to right among those at the same height.

## Global keyboard shortcut

Screen Ruler is designed to be ephemeral — capture, measure, quit. A global keyboard shortcut lets you summon it instantly without a persistent daemon. The install scripts take the binary next to them (as in a release archive), else `target/release/` (after `cargo build --release`), or the one given with `-b` / `-Binary`.

### Linux

```bash
./install-linux.sh            # installs to the current directory
./install-linux.sh -d ~/bin   # or specify a directory
```

The script copies the binary, installs a `.desktop` entry with its icon, and automatically registers a **Super+Shift+R** shortcut for the detected desktop environment (GNOME, KDE Plasma, Hyprland, Sway). The `.desktop` entry starts Screen Ruler with `--delay 300`, so that the application list has finished closing when the screenshot is taken. On KDE Plasma the entry has no delay, because the shortcut starts that same entry; started from the application menu, the screenshot may show the menu closing. The shortcut has no delay on any desktop.

On GNOME, the script also allows Screen Ruler, when started from the application list, to take screenshots without the permission prompt. GNOME shows that prompt only to the focused app, and Screen Ruler has no window before its screenshot, so without this, Screen Ruler started from the application list would quit at once. If the permission is already set to "no", the script keeps it. To withdraw the permission, set it to "no": Screen Ruler started from the application list then quits at once again.

```sh
gdbus call --session --dest org.freedesktop.impl.portal.PermissionStore --object-path /org/freedesktop/impl/portal/PermissionStore --method org.freedesktop.impl.portal.PermissionStore.SetPermission screenshot true screenshot screen-ruler "['no']"
```

To allow it by hand, for example for a desktop entry of your own, run the same command with `"['yes']"` in place of `"['no']"`, and with the entry's file name without `.desktop` in place of `screen-ruler`.

### macOS

After [building from source](#build-from-source):

```bash
./install-macos.sh            # installs to the current directory
./install-macos.sh -d ~/bin   # or specify a directory
```

The script copies the binary and creates an Automator Quick Action ("Launch Screen Ruler"). Then bind a shortcut (e.g. **⌘⇧R**) in **System Settings → Keyboard → Keyboard Shortcuts → Services**.

### Windows

In PowerShell:

```powershell
.\install-windows.ps1                                               # installs to the current directory
.\install-windows.ps1 -InstallDir "$env:LOCALAPPDATA\screen-ruler"  # or specify a directory
```

The script copies the binary, adds it to the user `PATH`, and creates a Start Menu shortcut with a **Ctrl+Shift+R** hotkey.

---

For manual setup on any platform, see [docs/manual-shortcut-setup.md](docs/manual-shortcut-setup.md).

## Known limitations

- Tested live on GNOME Wayland (mixed scales, several monitors) and Windows 11 (several monitors, one rotated). KDE, wlroots compositors (Sway, Hyprland), X11 and macOS haven't been tested yet.

## Contributing

The Rust workspace is in `crates/`: `ruler-core` holds everything that doesn't depend on the UI toolkit (capture, edge detection, measurement, colour, clipboard, interaction state), and `ruler-app` is the Slint UI. [docs/architecture.md](docs/architecture.md) explains how the code fits together.

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

CI runs the same checks on Linux, Windows and macOS for every pull request. To run them locally before each push, enable the pre-push hook, as described in [.githooks/pre-push](.githooks/pre-push).

## License

screen-ruler is licensed under the MIT License. See the [LICENSE](LICENSE) file for details.

The UI is built with [Slint](https://slint.dev), used under the [Slint Royalty-free Desktop, Mobile and Web Applications License](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md).

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)
