# Architecture

A map of the code for a first-time contributor. The module doc (`//!`) at the top of each file is
the authority on that file; this page says where things live and how they fit together.

## Overview

```text
           ruler-core (no UI types)                    ruler-app (Slint on winit)
  ┌────────────────────────────────────┐      ┌──────────────────────────────────────┐
  │ capture    one image per monitor   │─────►│ main.rs      one overlay per monitor │
  │ analysis   edges + regions         │◄────►│ analysis.rs  worker thread           │
  │ measure, boundary, color           │◄─────│ surface.rs   logical px ↔ image px   │
  │ state      RulerState              │◄─────│ app.rs       window callbacks        │
  │              └── Command ──────────│─────►│ app.rs       carries out commands    │
  │ clipboard  text and PNG            │◄─────│ app.rs       copies the result       │
  │                                    │      │ export.rs    cuts the export image   │
  └────────────────────────────────────┘      └──────────────────────────────────────┘
```

A run goes like this:

1. `main.rs` parses the command line, waits for `--delay`, and captures every monitor before any
   window exists. It then opens one `Overlay` per monitor, showing the frozen screenshot, pinned
   borderless fullscreen on the output it was captured from.
2. `App::start` wires each window's callbacks and starts the first edge analysis on a background
   thread.
3. Each callback (pointer, wheel, key, panel) becomes a change to `RulerState`. The app then
   pushes what each window shows into its Slint properties.
4. The state emits `Command`s (quit, copy text, copy image, re-analyse), which the app carries
   out: clipboard, image export, a new analysis, or the end of the event loop.

## `ruler-core`

Everything that is not UI. It does not depend on Slint and needs no display, so all of it is
tested headlessly.

- `capture/mod.rs`: captures each monitor on its own, so each keeps its resolution and scale.
  Picks the backend per platform and sorts monitors top to bottom, left to right.
  - `wayland.rs`: `wlr-screencopy` on wlroots compositors, and the output layout.
  - `portal.rs`: the desktop portal on GNOME and KDE; one desktop PNG cut back per monitor.
  - `x11.rs`: RandR for the layout, `GetImage` for the pixels.
  - `xcap_backend.rs`: macOS and Windows, through xcap. Not built on Linux.
- `analysis.rs`: one monitor's edge map and regions, with all monitors analysed in parallel.
- `edges.rs`: the Canny edge detector, on colour (`canny_color`), the `EdgeMap` it returns, and
  the 0 to 100 sensitivity dial mapped onto the Canny thresholds.
- `regions.rs`: labels the free space between edges; backs container detection.
- `boundary.rs`: places an edge between two pixels, to a fraction of a pixel, from the image.
- `measure.rs`: rays, snapping, shrink-to-content and bounds, all over one edge map in image px.
- `color.rs`: averaged colour samples and their notations, for the eyedropper.
- `geometry.rs`: the coordinate types and the monitor geometry (see below).
- `hit.rs`: which placed annotation, and which part of it, lies under a point, for the right-click
  removal and the edit mode's highlight, handles and moves; and where a dragged part goes.
- `clipboard.rs`: copies text and images. On Linux it prefers `wl-copy`, `xclip` or `xsel`,
  because there the clipboard empties when the copying app quits, unless a clipboard manager
  keeps it.
- `state.rs`: the interaction state machine: modes, drags, annotations, the move of an annotation
  in progress, the edit history that undo and redo walk, the hold-to-confirm discard. It holds no
  windowing or drawing types, so this logic is tested without a display; side effects leave
  through `RulerState::take_commands`. "Mode" means two things there: the measurement modes of the
  `modes!` table, and quick versus session mode (`RulerState::session`).

## `ruler-app`

The Slint application, built as the `screen-ruler` binary.

- `src/main.rs`: the entry point (see the run above). On Windows it also sets the GUI subsystem
  and attaches to the parent console.
- `src/app.rs`: the controller. Owns the `RulerState`, one `Surface` per monitor and the
  windows; turns callbacks into state changes and commands into actions, and renders a `Live`
  value per window. It also holds `help_lines`, the in-app shortcut help.
- `src/surface.rs`: one monitor as the UI sees it, and the measurement conversions between
  logical px and image px: rays, snap, container, shrink, colour sample, and a moved annotation
  measured again where it lands.
- `src/analysis.rs`: runs the core analysis on a worker thread, holds `DEBOUNCE`, and turns an
  edge map into an image to draw. The debounce timer and the generation counter that drops a
  stale run are in `app.rs` (`App::analyse`, `App::analysed`).
- `src/input.rs`: wheel notches, click versus drag, the edge-preview and help fades. No Slint
  types, so all of it is unit-tested.
- `src/placement.rs`: matches a captured monitor to the window system's output, by name and
  then by position.
- `src/export.rs`: the image export. Cuts each window's part of a region out of its snapshot and
  stitches the parts of a region that spans screens into one image.
- `src/cli.rs`: hand-written argument parsing, `--help`, and `KEYS`, the list of bound keys that
  tests check against the README and both help texts.
- `ui/overlay.slint`: the overlay window and every measurement mark, in window logical px.
- `ui/panel.slint`: the controls panel and the shortcut help.
- `ui/theme.slint`: shared colours, sizes and fonts. Take them from here, do not hardcode them.
- `build.rs`: embeds the icon in the Windows executable.
- `assets/`: the icon as SVG (window icon and Linux desktop entry), as ICO (Windows), and
  `make-ico.py`, which draws the ICO; and the PNG masks a guide's dashes are tiled from, with
  `make-guide-masks.py`, which draws them.

## Coordinates and scales

Mixing up these units is the easiest way to break multi-monitor support. The first three names
are those of `geometry.rs`:

- **Monitor logical px.** The overlay window's logical px: the pointer, all Slint drawing, the
  measurements shown, and `geometry::Point` and `Rect`. Origin at the monitor's top-left.
- **Monitor image px.** The device px of one monitor's capture: the screenshot, `EdgeMap`,
  `RegionMap`, `measure.rs` and `boundary.rs`. A boundary is a fractional position between pixels.
- **Virtual device px.** `MonitorGeometry::position`: where the capture backend says a monitor
  sits on the desktop. Used to match outputs in `placement.rs`.
- **The desktop frame.** The window system's shared frame, which relates one window's px to
  another's when an export region spans screens. It is in logical px on Wayland and macOS and in
  physical px on X11 and Windows (`capture::desktop_frame_is_logical`).

Where the conversions live:

- Logical px ↔ image px, for measuring: `surface.rs`, with the helpers in `geometry.rs`
  (`logical_to_image`, `scale_from_widths`). The scale is image px per logical px of the window,
  re-derived from the window's real width (`Surface::reconcile_scale`), because the scale a
  compositor advertises is wrong under fractional scaling.
- Logical px → desktop frame: `export::frame_units`, which also accounts for a
  `SLINT_SCALE_FACTOR` override; `App::lay_out_export` places each window.
- Logical px → snapshot px → image px, for the export: `export.rs`. It cuts the region at the
  window's own scale factor (`Rect::device_crop`), and resamples to the capture's resolution
  when the two differ.

## Design decisions

### The edge detector is hand-written

`edges.rs` implements Canny itself (blur, Sobel, non-maximum suppression, hysteresis) instead of
using `imageproc::edges::canny`:

- **Colour.** The app runs `canny_color`, which keeps at each pixel the gradient of the channel
  that changes most. imageproc's `canny` takes a `GrayImage`, so a boundary between two colours
  of equal brightness would be lost.
- **Calibration.** imageproc blurs with a Gaussian of sigma 1.4 and finds the gradient direction
  with `atan2`; `edges.rs` uses a 5-tap binomial blur (sigma about 1.0) and integer ratios. The
  edges differ, so the sensitivity curve and `DEFAULT_SENSITIVITY`, tuned on this pipeline,
  would need recalibrating.
- **Dependencies.** Even with its default features off, imageproc requires `nalgebra`, `approx`,
  `num` and `rand_distr`, none of which the build uses today.
- **`EdgeMap` would stay.** imageproc returns a `GrayImage`, while `measure.rs` and `regions.rs`
  need `EdgeMap` and its `count`, `any_in_row` and `any_in_column`. Only the pipeline would go.

The cost is that the detector is ours to maintain. The tests in `edges.rs` pin the cases a
hand-written one gets wrong: zero and extreme thresholds, degenerate images, hue-only boundaries.

## Slint pitfalls

- **An element with no `x` or `y` is centred in its parent.** A sizeless layer of marks puts every
  mark off by half its parent. Give mark layers `width: 100%; height: 100%`, as `overlay.slint`
  does.
- **A property named like a built-in function hides it.** A `max` property makes `max()`
  unreachable inside that component; this is why the slider's property is `maximum`.
- **Replacing a model rebuilds its rows**, and a slider being dragged loses its grab. Keep one
  `VecModel` per window and update its rows in place (`sync` in `app.rs`).
- **`Path` has no dash pattern.** Draw dashed lines as short rectangles (`Dashes` in
  `overlay.slint`) or spell the dashes out as segments (`ModeIcon` in `panel.slint`).
- **A callback must not reach the app while it is borrowed.** Every callback goes through
  `with_app`, which borrows the app's `RefCell` mutably. A Slint call that runs change handlers
  at once, such as `take_snapshot`, made while the app is borrowed panics: defer it with a timer,
  as `App::schedule_image_copy` does.
- **Check easing names.** `ease-out-cubic` does not exist; `ease-out`, `ease-out-quad`,
  `ease-out-quart` and others do.

## Checks

Run the three commands in [`working-rules.md`](../.claude/rules/working-rules.md#checks) before
pushing: `cargo fmt --check`, `cargo clippy` with warnings as errors, and `cargo test`. CI
([`ci.yml`](../.github/workflows/ci.yml)) runs clippy and the tests on Linux, Windows and macOS,
and the format check on Linux.
