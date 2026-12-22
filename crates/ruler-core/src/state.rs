//! Interaction state and the rules that govern it.
//!
//! Deliberately free of any windowing or drawing types: the UI layer reads this
//! and renders it, and side effects the shell must perform (quit, clipboard)
//! leave through [`RulerState::take_commands`]. That keeps the behaviour that
//! is easy to get wrong — mode switching, undo/redo, the hold-to-confirm
//! discard — testable without a display.

use std::time::{Duration, Instant};

use crate::color::Sample;
use crate::geometry::{Point, Rect};
use crate::hit::{self, Grip};

/// How long a discard's key or button must be held to confirm it.
const HOLD_TO_CONFIRM: Duration = Duration::from_millis(1000);
/// How long the discard prompt stays up once nothing holds it, so it can be
/// read.
const PROMPT_DURATION: Duration = Duration::from_millis(1500);
/// Close requests carry no key release: a hold by close requests lasts while
/// they keep coming, and ends when none has come for this long. Where a held
/// Alt+F4 repeats (GNOME's Mutter sends a single close instead), it does so
/// once its repeat delay has passed, every 30–40 ms by default and every
/// 400 ms or so at the slowest Windows setting, which still keeps the hold
/// going. A single close, or a burst from a dash Quit, stops at once.
///
/// The first close lapses before the repeats start, as the usual repeat delay
/// (500–660 ms) is longer than this gap: a held Alt+F4 fills the bar from its
/// first repeat, and so takes about the repeat delay plus a second.
const CLOSE_HOLD_GAP: Duration = Duration::from_millis(450);
/// How long transient session feedback stays on screen.
const FEEDBACK_DURATION: Duration = Duration::from_millis(1200);
/// How long the help overlay lingers at start-up before fading.
pub const HELP_AUTO_HIDE: Duration = Duration::from_millis(2000);
/// Fade duration for the help overlay.
pub const HELP_FADE: Duration = Duration::from_millis(220);
/// How long the edge map is flashed after a sensitivity change.
pub const EDGE_PREVIEW: Duration = Duration::from_millis(1000);

/// Slider and wheel adjustment bounds.
pub const SNAP_DISTANCE_MAX: f32 = 30.0;
pub const COLOR_RADIUS_MAX: f32 = 24.0;
/// Top of the sensitivity dial, whose bottom is 0: the slider's maximum and
/// the range `--sensitivity` accepts and `--help` and the README state. The
/// mapping onto Canny thresholds in `edges` places its anchors on this 0..100
/// scale, so moving the top means retuning them.
pub const SENSITIVITY_MAX: f32 = 100.0;
/// Default edge-snap radius in logical pixels.
pub const DEFAULT_SNAP_DISTANCE: f32 = 10.0;

/// The dials while a guide is placed, whatever the mode: a guide snaps, so it
/// needs the two dials snapping depends on, the snap radius first, for the
/// wheel, then the sensitivity that decides whether there is an edge to snap
/// to. The mode's own first dial may be neither, such as the crosshair's
/// sensitivity or the colour picker's radius.
const GUIDE_CONTROLS: &[Control] = &[Control::SnapDistance, Control::Sensitivity];

/// Below this delta a line counts as near-horizontal or near-vertical, and both
/// the distance summary and the distance overlay drop their per-axis breakdown.
pub const DELTA_BREAKDOWN_THRESHOLD: f32 = 8.0;

/// A dial a mode puts on the controls panel.
///
/// A mode declares an ordered list of these. The panel shows all of them, and
/// the wheel drives the first. While a guide is placed, the guide's own list,
/// [`GUIDE_CONTROLS`], takes the mode's place. Modes that snap need two — the snap radius and
/// the sensitivity that decides whether there is an edge there to snap to — and
/// with one dial per mode, point distance would snap against an edge map it had
/// no way to tune.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Sensitivity,
    SnapDistance,
    ColorRadius,
}

impl Control {
    /// Label shown to the left of the slider.
    pub fn title(self) -> &'static str {
        match self {
            Control::Sensitivity => "Sensitivity",
            Control::SnapDistance => "Snap distance",
            Control::ColorRadius => "Average",
        }
    }

    pub fn max(self) -> f32 {
        match self {
            Control::Sensitivity => SENSITIVITY_MAX,
            Control::SnapDistance => SNAP_DISTANCE_MAX,
            Control::ColorRadius => COLOR_RADIUS_MAX,
        }
    }

    /// True when the read-out also reports how many edges the threshold found.
    pub fn reports_edges(self) -> bool {
        matches!(self, Control::Sensitivity)
    }
}

/// Declares the measurement modes and everything that varies between them.
///
/// One table, one source of truth. The enum, the `1`..`6` shortcut digits, the
/// panel sliders, the wheel target and the snapping rule all come from it, so
/// they cannot disagree. Written out as separate `match` arms across files, the
/// same mapping drifts: a mode can offer a snap slider that never applies, or
/// snap using a value the panel does not show.
///
/// Only facts that genuinely vary per mode belong here. Whether a mode snaps is
/// *not* one of them: it is exactly "does this mode offer the snap dial", so it
/// is derived below rather than declared. A column that restates another column
/// is a column that can contradict it.
///
/// Deliberately not in this table either: the button icons. They belong to
/// the UI layer (`ruler-app`), because naming them here would drag drawing
/// code into a module meant to stay free of it. An exhaustive `match` there
/// keeps them complete.
macro_rules! modes {
    (@one $_variant:ident) => { 1usize };

    ($(
        $(#[$meta:meta])*
        $variant:ident => controls [$($control:ident),+], rect $rect:literal,
                          label $label:literal, export $export:literal, hint $hint:literal;
    )+) => {
        /// The measurement modes.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Mode {
            $($(#[$meta])* $variant,)+
        }

        /// How many modes there are, and therefore how many number keys bind.
        pub const MODE_COUNT: usize = 0 $(+ modes!(@one $variant))+;

        /// The most dials any one mode declares, and so the most slider rows the
        /// panel can ever show. Derived from the table so the panel can size
        /// itself without a heap allocation and without a number to keep in step.
        pub const MAX_CONTROLS: usize = {
            let mut max = 0;
            $(
                let count = 0 $(+ modes!(@one $control))+;
                if count > max {
                    max = count;
                }
            )+
            max
        };

        impl Mode {
            pub const ALL: [Mode; MODE_COUNT] = [$(Mode::$variant),+];

            /// Zero-based index, matching the `1`..`6` number-key shortcuts.
            pub fn index(self) -> usize {
                self as usize
            }

            /// Inverse of [`Mode::index`].
            pub fn from_index(index: usize) -> Option<Mode> {
                Mode::ALL.get(index).copied()
            }

            /// The mode selected by a `1`-based number key, if that key binds.
            pub fn from_digit(digit: usize) -> Option<Mode> {
                Mode::from_index(digit.checked_sub(1)?)
            }

            /// The number key that selects this mode, as shown in its tooltip.
            pub fn digit(self) -> usize {
                self.index() + 1
            }

            /// Short name, shown on the button tooltip and in the CLI help.
            pub fn label(self) -> &'static str {
                match self { $(Mode::$variant => $label,)+ }
            }

            /// One-line description of what the mode measures, for `--help`.
            pub fn hint(self) -> &'static str {
                match self { $(Mode::$variant => $hint,)+ }
            }

            /// Heading used for this mode in the Markdown export.
            fn export_title(self) -> &'static str {
                match self { $(Mode::$variant => $export,)+ }
            }

            /// The dials this mode puts on the panel, in the order shown.
            pub fn controls(self) -> &'static [Control] {
                match self { $(Mode::$variant => &[$(Control::$control),+],)+ }
            }

            /// True for the modes driven by dragging a rectangle out by hand.
            pub fn is_rect_selection(self) -> bool {
                match self { $(Mode::$variant => $rect,)+ }
            }
        }
    };
}

// The `controls` column is aligned on the first line of each entry on purpose:
// reading straight down it is how you check that every mode offers the dials
// its behaviour actually depends on, which is the check two bugs failed.
//
// Every snapping mode lists SnapDistance first — the dial the wheel drives, and
// the one being adjusted most often while placing geometry — then Sensitivity,
// because a snap radius is useless over an edge map too coarse to find the edge.
//
// Shrink-to-fit deliberately does not snap: the shrink itself finds the content
// edges, so the drag only has to enclose the content roughly, and a corner
// pulled onto an edge inside it would start the shrink from a rect that already
// cuts into what it should keep. Its dial is the sensitivity, which is what
// decides what the shrink finds.
modes! {
    /// Cast rays outward from the cursor to the nearest edges.
    Crosshair   => controls [Sensitivity], rect false,
                   label "Crosshair", export "Crosshair",
                   hint "Measure to the nearest edges around the cursor";

    /// Drag a freehand rectangle.
    RectDrag    => controls [SnapDistance, Sensitivity], rect true,
                   label "Drag rectangle", export "Rectangle",
                   hint "Drag a rectangle, snapping to edges";

    /// Detect the enclosing container under the cursor.
    Container   => controls [Sensitivity], rect false,
                   label "Container detection", export "Rectangle",
                   hint "Detect the enclosing UI container";

    /// Drag a rectangle, then tighten it onto the content it encloses.
    ShrinkToFit => controls [Sensitivity], rect true,
                   label "Shrink-to-fit", export "Rectangle",
                   hint "Drag, then tighten onto the content inside";

    /// Sample a colour under the cursor.
    ColorPicker => controls [ColorRadius], rect false,
                   label "Color picker", export "Color",
                   hint "Sample a colour, optionally averaged";

    /// Measure between two placed points.
    Distance    => controls [SnapDistance, Sensitivity], rect false,
                   label "Point distance", export "Distance",
                   hint "Measure between two points";
}

/// Facts derived from the mode table rather than declared in it.
impl Mode {
    /// The mode's first dial: the one the wheel drives when no guide is being
    /// placed (see [`RulerState::controls`]).
    pub fn primary_control(self) -> Control {
        // The macro requires at least one control per mode, so this cannot panic.
        self.controls()[0]
    }

    /// True when the cursor is pulled onto nearby edges in this mode.
    ///
    /// Snapping *is* offering the snap-distance dial, so this reads the table
    /// rather than repeating it: a mode cannot end up snapping with no way to
    /// tune it, or offering a snap radius that never applies.
    pub fn snaps(self) -> bool {
        self.controls().contains(&Control::SnapDistance)
    }

    /// True for the modes that have nothing to show until the edge map is
    /// ready. The others work without it: the colour picker reads the
    /// screenshot, and dragging or placing points just does not snap yet.
    pub fn needs_edges(self) -> bool {
        matches!(self, Mode::Crosshair | Mode::Container)
    }
}

/// Which way a guide runs across its monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    Vertical,
    Horizontal,
}

impl Orientation {
    /// The other orientation, as G switches to while a guide is placed.
    pub fn turned(self) -> Orientation {
        match self {
            Orientation::Vertical => Orientation::Horizontal,
            Orientation::Horizontal => Orientation::Vertical,
        }
    }

    /// The position of a guide of this orientation through `point`: its x
    /// for a vertical guide, its y for a horizontal one.
    pub fn position(self, point: Point) -> f32 {
        match self {
            Orientation::Vertical => point.x,
            Orientation::Horizontal => point.y,
        }
    }

    /// `point` moved across a guide of this orientation, to `position`.
    pub(crate) fn moved_to(self, point: Point, position: f32) -> Point {
        match self {
            Orientation::Vertical => Point {
                x: position,
                ..point
            },
            Orientation::Horizontal => Point {
                y: position,
                ..point
            },
        }
    }

    /// The coordinate a guide's position is on.
    fn coordinate(self) -> &'static str {
        match self {
            Orientation::Vertical => "x",
            Orientation::Horizontal => "y",
        }
    }

    /// Heading used for a guide of this orientation in the Markdown export.
    fn export_title(self) -> &'static str {
        match self {
            Orientation::Vertical => "Vertical guide",
            Orientation::Horizontal => "Horizontal guide",
        }
    }

    /// Guides of this orientation, as a pair's Markdown line names them.
    fn plural(self) -> &'static str {
        match self {
            Orientation::Vertical => "vertical guides",
            Orientation::Horizontal => "horizontal guides",
        }
    }
}

/// A placed guide, as measuring sees it: a line on one monitor that crosshair
/// rays stop at and snapping catches, as they do a detected edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Guide {
    pub monitor: usize,
    pub orientation: Orientation,
    /// Its x when vertical, its y when horizontal, in its monitor's logical
    /// px.
    pub position: f32,
}

/// Two neighbouring parallel guides on one monitor, with no third parallel
/// guide between them: the distance between them is always shown, as a
/// bracket, and listed in the Markdown export.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuidePair {
    pub monitor: usize,
    pub orientation: Orientation,
    /// The lower position of the two, then the higher one.
    pub from: f32,
    pub to: f32,
}

impl GuidePair {
    /// The distance between the two guides, in logical px.
    pub fn distance(&self) -> f32 {
        self.to - self.from
    }

    /// Its Markdown line: `- 372 px between vertical guides at x = 40 and
    /// x = 412`, with `monitor` (such as ` on monitor 2`, or empty) at the
    /// end.
    fn markdown(&self, monitor: &str) -> String {
        format!(
            "- {} between {} at {} and {}{monitor}",
            format_distance(self.distance()),
            self.orientation.plural(),
            format_guide(self.orientation, self.from),
            format_guide(self.orientation, self.to),
        )
    }
}

/// What crosshair rays stop at and snapping catches, besides the screen's
/// boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MeasuredTo {
    /// Detected edges and guides, whichever comes first: the default.
    #[default]
    EdgesAndGuides,
    /// Guides only, detected edges ignored: while Shift is held in a
    /// session.
    GuidesOnly,
}

impl MeasuredTo {
    /// What a measurement taken at two points, one at `self` and one at
    /// `other`, is measured to: guides only when both points were.
    pub fn both(self, other: MeasuredTo) -> MeasuredTo {
        if self == MeasuredTo::GuidesOnly && other == MeasuredTo::GuidesOnly {
            MeasuredTo::GuidesOnly
        } else {
            MeasuredTo::EdgesAndGuides
        }
    }

    /// What a measurement's Markdown line ends with, to say how it was
    /// measured: nothing by default, ` (guides only)` for guides only.
    fn markdown_suffix(self) -> &'static str {
        match self {
            MeasuredTo::EdgesAndGuides => "",
            MeasuredTo::GuidesOnly => " (guides only)",
        }
    }
}

/// What a placed annotation records.
#[derive(Clone, Debug, PartialEq)]
pub enum AnnotationKind {
    Crosshair {
        /// Ray endpoints in logical pixels, monitor-local.
        north: f32,
        south: f32,
        west: f32,
        east: f32,
        /// What the rays stopped at, which its Markdown line says.
        measured_to: MeasuredTo,
    },
    Rect {
        width: f32,
        height: f32,
        /// Which of the rectangle modes measured it, for its heading in the
        /// Markdown export. Each other kind is measured by one mode only.
        mode: Mode,
        /// What its corners snapped onto, which its Markdown line says.
        measured_to: MeasuredTo,
    },
    Color {
        sample: Sample,
        radius: f32,
    },
    Distance {
        to_x: f32,
        to_y: f32,
        /// What its points snapped onto, which its Markdown line says.
        measured_to: MeasuredTo,
    },
    /// A line across the whole monitor, through the annotation's `at`. No
    /// mode measures it: G places it in any mode.
    Guide {
        orientation: Orientation,
    },
}

impl AnnotationKind {
    /// Heading used for it in the Markdown export: its mode's, or, for a
    /// guide, its orientation's.
    fn export_title(&self) -> &'static str {
        match self {
            AnnotationKind::Crosshair { .. } => Mode::Crosshair.export_title(),
            AnnotationKind::Rect { mode, .. } => mode.export_title(),
            AnnotationKind::Color { .. } => Mode::ColorPicker.export_title(),
            AnnotationKind::Distance { .. } => Mode::Distance.export_title(),
            AnnotationKind::Guide { orientation } => orientation.export_title(),
        }
    }

    /// What it was measured to. A colour and a guide measure to nothing, so
    /// they have the default, which their Markdown line does not mention.
    pub(crate) fn measured_to(&self) -> MeasuredTo {
        match self {
            AnnotationKind::Crosshair { measured_to, .. }
            | AnnotationKind::Rect { measured_to, .. }
            | AnnotationKind::Distance { measured_to, .. } => *measured_to,
            AnnotationKind::Color { .. } | AnnotationKind::Guide { .. } => MeasuredTo::default(),
        }
    }
}

/// One persistent annotation placed in session mode.
#[derive(Clone, Debug, PartialEq)]
pub struct Annotation {
    /// Anchor point: the cursor for crosshair/colour, the top-left for a
    /// rectangle, point A for a distance. For a guide, the point it was
    /// placed at: its x for a vertical guide, or its y for a horizontal one,
    /// is the guide's position.
    pub at: Point,
    pub kind: AnnotationKind,
}

#[cfg(test)]
impl Annotation {
    /// A placed rectangle, the simplest annotation to stand in for "some work
    /// has been done".
    pub fn test_rect(x: f32, y: f32, width: f32, height: f32) -> Annotation {
        Annotation {
            at: Point { monitor: 0, x, y },
            kind: AnnotationKind::Rect {
                width,
                height,
                mode: Mode::RectDrag,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        }
    }
}

impl Annotation {
    /// Whether it is worth keeping as an annotation: a rectangle only when
    /// it is [`placeable`], any other kind always.
    fn placeable(&self) -> bool {
        match self.kind {
            AnnotationKind::Rect { width, height, .. } => placeable(&Rect {
                monitor: self.at.monitor,
                x: self.at.x,
                y: self.at.y,
                width,
                height,
            }),
            _ => true,
        }
    }

    /// The measurement string shown next to the annotation and copied out.
    pub fn measurement_text(&self) -> String {
        match &self.kind {
            AnnotationKind::Crosshair {
                north,
                south,
                west,
                east,
                ..
            } => format_size(east - west, south - north),
            AnnotationKind::Rect { width, height, .. } => format_size(*width, *height),
            AnnotationKind::Color { sample, .. } => sample.summary(),
            AnnotationKind::Distance { to_x, to_y, .. } => {
                format_distance_summary(self.at.x, self.at.y, *to_x, *to_y)
            }
            AnnotationKind::Guide { orientation } => {
                format_guide(*orientation, orientation.position(self.at))
            }
        }
    }
}

/// One undoable change to the annotations, as the undo and redo history
/// records it. Each carries what it takes to make it again and to take it
/// back: an annotation goes back to its own place in the list, as that
/// order decides the Markdown order and which of two overlapping guide
/// labels is hidden.
#[derive(Debug)]
enum Edit {
    /// `annotation` was placed, at `index`: the end of the list then.
    Add {
        index: usize,
        annotation: Annotation,
    },
    /// `annotation` was removed from `index`.
    Remove {
        index: usize,
        annotation: Annotation,
    },
    /// The annotation at `index` was moved, from `before` to `after`. It
    /// keeps its place in the list.
    Move {
        index: usize,
        before: Annotation,
        after: Annotation,
    },
}

impl Edit {
    /// Makes the change on `annotations`, as it was when it was recorded.
    fn apply(&self, annotations: &mut Vec<Annotation>) {
        match self {
            Edit::Add { index, annotation } => insert(annotations, *index, annotation),
            Edit::Remove { index, .. } => remove(annotations, *index),
            Edit::Move { index, after, .. } => replace(annotations, *index, after),
        }
    }

    /// Takes the change back on `annotations`, as they were right after it.
    fn revert(&self, annotations: &mut Vec<Annotation>) {
        match self {
            Edit::Add { index, .. } => remove(annotations, *index),
            Edit::Remove { index, annotation } => insert(annotations, *index, annotation),
            Edit::Move { index, before, .. } => replace(annotations, *index, before),
        }
    }
}

/// Inserts a copy of `annotation` at `index`, or at the end when the list is
/// shorter. The history replays edits in order, so the index is always in
/// range; the clamp only keeps a broken history from panicking.
fn insert(annotations: &mut Vec<Annotation>, index: usize, annotation: &Annotation) {
    annotations.insert(index.min(annotations.len()), annotation.clone());
}

/// Removes the annotation at `index`, if there is one; see [`insert`].
fn remove(annotations: &mut Vec<Annotation>, index: usize) {
    if index < annotations.len() {
        annotations.remove(index);
    }
}

/// Puts a copy of `annotation` in place of the one at `index`, if there is
/// one; see [`insert`].
fn replace(annotations: &mut [Annotation], index: usize, annotation: &Annotation) {
    if let Some(slot) = annotations.get_mut(index) {
        *slot = annotation.clone();
    }
}

/// A placed annotation being moved by a drag in the edit mode, from the
/// press until the release, Esc or anything else that ends it.
#[derive(Clone, Debug, PartialEq)]
pub struct Moving {
    /// Where the annotation is in the list. It keeps its place.
    pub index: usize,
    /// The part grabbed, on `before`.
    pub grip: Grip,
    /// The part under the pointer now, on the annotation as it is drawn:
    /// `grip`, or the opposite side or corner of a rectangle turned over.
    pub grip_now: Grip,
    /// The annotation as it was at the press: what a cancelled move
    /// restores, and what the move is measured from.
    pub before: Annotation,
    /// Whether the pointer has travelled since the press, which makes the
    /// release a move rather than a click.
    pub travelled: bool,
}

/// Whether a rectangle is worth placing as an annotation: anything but a
/// point. A line, under a pixel on one side only, still measures its length.
/// A move that would leave less is put back ([`RulerState::finish_move`]).
pub fn placeable(rect: &Rect) -> bool {
    rect.width >= 1.0 || rect.height >= 1.0
}

/// Formats a width/height pair the way the measurement label shows it.
pub fn format_size(width: f32, height: f32) -> String {
    format!(
        "{} \u{00D7} {} px",
        width.abs().round(),
        height.abs().round()
    )
}

/// Formats a scalar pixel distance with at most one decimal place.
pub fn format_distance(value: f32) -> String {
    format!("{} px", format_tenths(value))
}

/// Formats a guide's position as its label shows it, without a unit, to at
/// most one decimal place: `x = 412`, `y = 230.5`.
pub fn format_guide(orientation: Orientation, position: f32) -> String {
    format!("{} = {}", orientation.coordinate(), format_tenths(position))
}

/// A pixel value to at most one decimal place, without its unit.
fn format_tenths(value: f32) -> String {
    let rounded = (value * 10.0).round() / 10.0;
    if (rounded - rounded.round()).abs() < f32::EPSILON {
        format!("{}", rounded.round())
    } else {
        format!("{rounded:.1}")
    }
}

/// Whether a distance is diagonal enough to be worth breaking down into
/// Δx and Δy. Judged on the rounded deltas, the ones the breakdown prints, so
/// the overlay's legs and the copied summary always agree.
pub fn shows_delta_breakdown(dx: f32, dy: f32) -> bool {
    dx.abs().round().min(dy.abs().round()) > DELTA_BREAKDOWN_THRESHOLD
}

/// Formats the full A-to-B summary, adding a per-axis breakdown only when the
/// line is meaningfully diagonal.
pub fn format_distance_summary(ax: f32, ay: f32, bx: f32, by: f32) -> String {
    let dx = bx - ax;
    let dy = by - ay;
    let distance = (dx * dx + dy * dy).sqrt();
    let mut summary = format!(
        "A({}, {}) \u{2192} B({}, {}) \u{2014} {}",
        ax.round(),
        ay.round(),
        bx.round(),
        by.round(),
        format_distance(distance)
    );
    if shows_delta_breakdown(dx, dy) {
        summary.push_str(&format!(
            " (\u{0394}x={}, \u{0394}y={})",
            dx.abs().round(),
            dy.abs().round()
        ));
    }
    summary
}

/// An action that discards work, and so is held to confirm it when there
/// are annotations to lose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destructive {
    /// Leave session mode via Tab.
    ToggleSession,
    /// Leave session mode via the SESSION badge.
    SessionButton,
    /// Escape.
    Escape,
    /// Q.
    Quit,
    /// A close request from the window manager, such as Alt+F4.
    Close,
}

impl Destructive {
    /// What to do to confirm the action, shown while it is held and for a
    /// while after a hold that ended too early.
    fn prompt(self) -> &'static str {
        match self {
            Destructive::ToggleSession => "Hold Tab to discard annotations",
            Destructive::SessionButton => "Hold SESSION to discard annotations",
            Destructive::Escape => "Hold Esc to discard annotations",
            Destructive::Quit => "Hold Q to discard annotations and quit",
            // A close request comes from the window manager, through keys or
            // a button the app cannot know, and a held close may arrive as a
            // single request, so the prompt points to Q, which can be held.
            Destructive::Close => "Hold Q to discard annotations and quit",
        }
    }
}

/// A destructive action being held, which confirms once held for
/// [`HOLD_TO_CONFIRM`].
#[derive(Clone, Copy, Debug)]
struct Hold {
    action: Destructive,
    /// When the press that started the hold came.
    since: Instant,
    /// When the latest close request came. Only a [`Destructive::Close`]
    /// hold reads it: see [`CLOSE_HOLD_GAP`].
    last_close: Instant,
    /// Whether a frame has already found the hold full. It confirms on the
    /// frame after, so that a release queued behind that frame's timer is
    /// handled first.
    seen_full: bool,
}

impl Hold {
    /// How long the hold has lasted by `now`. A close hold counts only up to
    /// its latest close request: with no release to end it, the user may have
    /// let go any time since.
    fn held(&self, now: Instant) -> Duration {
        let held_until = match self.action {
            Destructive::Close => self.last_close,
            _ => now,
        };
        held_until.saturating_duration_since(self.since)
    }

    fn is_full(&self, now: Instant) -> bool {
        self.held(now) >= HOLD_TO_CONFIRM
    }
}

/// A side effect for the shell to carry out.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Quit,
    /// Copy text, then quit. Used by the "measure and go" quick flow and by
    /// the session's Markdown copy. A copy that fails in a session does not
    /// quit, so the annotations are not lost.
    CopyTextAndQuit(String),
    /// Copy the given region as an image of the screen with its annotations,
    /// then quit. The rect is in its monitor's logical px and may extend past
    /// that monitor onto others. A copy that fails does not quit, so the
    /// annotations are not lost.
    CopyImageAndQuit(Rect),
    /// Edge thresholds changed; re-analyse every monitor.
    Recompute,
}

/// A value that stops being reported once its deadline passes.
///
/// Both the discard prompt a hold leaves up and the transient feedback message
/// are "show this until it times out", so they share one implementation rather
/// than each hand-rolling the same expiry check.
struct Expiring<T>(Option<(T, Instant)>);

impl<T> Expiring<T> {
    fn new() -> Self {
        Self(None)
    }

    fn set(&mut self, value: T, lifetime: Duration) {
        self.0 = Some((value, Instant::now() + lifetime));
    }

    fn clear(&mut self) {
        self.0 = None;
    }

    /// The value, if one is set and unexpired. Drops it once it has expired.
    fn get(&mut self) -> Option<&T> {
        if matches!(&self.0, Some((_, expiry)) if Instant::now() >= *expiry) {
            self.0 = None;
        }
        self.0.as_ref().map(|(value, _)| value)
    }
}

/// In-progress rectangle drag.
#[derive(Clone, Copy, Debug, Default)]
pub struct DragState {
    pub active: bool,
    pub has_selection: bool,
    pub monitor: usize,
    pub start: (f32, f32),
    pub end: (f32, f32),
    /// Raw cursor position when the button went down, before snapping.
    ///
    /// Kept apart from `start` so that "did the user drag or just click?" is
    /// answered by where the cursor actually went. Measuring it from the
    /// snapped corners instead makes a real drag that begins and ends inside
    /// one edge's snap radius collapse to zero length and be thrown away.
    pub press: (f32, f32),
    /// What the start corner was taken to: guides only when Shift was held
    /// at the press. See [`RulerState::rect_measured_to`].
    pub start_measured_to: MeasuredTo,
}

impl DragState {
    /// A drag just pressed on `monitor`: both corners at `start`, with the
    /// raw cursor at `press`.
    pub fn pressed(monitor: usize, start: (f32, f32), press: (f32, f32)) -> Self {
        Self {
            active: true,
            has_selection: false,
            monitor,
            start,
            end: start,
            press,
            start_measured_to: MeasuredTo::EdgesAndGuides,
        }
    }

    /// Moves the free corner to `to`, where something placed now would
    /// land, while the drag is active and `to` is on its monitor: another
    /// monitor's coordinates are in a different space.
    pub fn follow(&mut self, to: Option<Point>) {
        if !self.active {
            return;
        }
        if let Some(to) = to.filter(|to| to.monitor == self.monitor) {
            self.end = (to.x, to.y);
        }
    }

    /// True when the cursor travelled far enough for this to count as a drag
    /// rather than a click.
    ///
    /// Reads `press` — the raw cursor at button-down — deliberately. Answering
    /// this from `start`/`end` reads the *snapped* corners, and a real drag that
    /// begins and ends within one edge's snap radius has identical corners, so
    /// it would be thrown away as a click.
    pub fn is_drag(&self, pointer: (f32, f32), threshold: f32) -> bool {
        let moved = (pointer.0 - self.press.0)
            .abs()
            .max((pointer.1 - self.press.1).abs());
        moved >= threshold
    }

    /// The normalised selection, or `None` when nothing is selected.
    pub fn rect(&self) -> Option<Rect> {
        if !self.has_selection && !self.active {
            return None;
        }
        Some(Rect {
            monitor: self.monitor,
            x: self.start.0.min(self.end.0),
            y: self.start.1.min(self.end.1),
            width: (self.end.0 - self.start.0).abs(),
            height: (self.end.1 - self.start.1).abs(),
        })
    }

    fn clear(&mut self) {
        self.active = false;
        self.has_selection = false;
    }
}

/// A guide being placed: from G, or the Guide button, until a click places it
/// or something cancels it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuidePlacement {
    pub orientation: Orientation,
    /// Where a click would place it: the cursor, moved across the guide onto
    /// an edge when one is in range. `None` until the pointer is known.
    pub at: Option<Point>,
    /// Whether `at` was pulled onto an edge.
    pub snapped: bool,
}

impl GuidePlacement {
    /// Moves the preview to `pointer`, or, when an edge was in range there,
    /// across to `snapped`, the position the guide snaps to.
    pub fn follow(&mut self, pointer: Point, snapped: Option<f32>) {
        self.snapped = snapped.is_some();
        self.at = Some(snapped.map_or(pointer, |position| {
            self.orientation.moved_to(pointer, position)
        }));
    }
}

/// The whole application's interaction state.
pub struct RulerState {
    pub mode: Mode,
    pub sensitivity: f32,
    pub snap_distance: f32,
    pub color_radius: f32,

    pub session: bool,
    /// The placed annotations, in the order they were placed. Changed only
    /// through edits, which [`Self::undo`] and [`Self::redo`] walk, and
    /// cleared with them when the session ends; and by a move in progress,
    /// which ends in one edit or puts the annotation back.
    pub annotations: Vec<Annotation>,
    /// The edits made, the latest last, and those undone, the latest undone
    /// last.
    undo_stack: Vec<Edit>,
    redo_stack: Vec<Edit>,
    /// The annotation being moved, if any: see [`Self::start_move`].
    moving: Option<Moving>,

    /// Cursor position, absent until the pointer first enters a window.
    pub pointer: Option<Point>,
    /// Monitor that owns the controls panel.
    ///
    /// Follows the cursor, but starts on the first monitor so the panel and the
    /// shortcut overlay are visible immediately, before the mouse has moved and
    /// told anyone where it is.
    pub active_monitor: usize,
    /// Cursor pulled onto a nearby edge, when one was in range.
    pub snapped: Option<Point>,

    pub drag: DragState,
    /// Container under the cursor, in the container mode.
    pub container: Option<Rect>,
    /// Colour under the cursor, in the eyedropper mode.
    pub sample: Option<(Point, Sample)>,
    /// First placed point, while awaiting the second. Set it with
    /// [`Self::set_distance_anchor`], which records `anchor_measured_to`.
    pub distance_anchor: Option<Point>,
    /// What the first point was taken to, for
    /// [`Self::distance_measured_to`].
    anchor_measured_to: MeasuredTo,
    /// The guide being placed, if any. Only ever set in a session.
    pub guide: Option<GuidePlacement>,
    /// Guides only while Shift is held in a session; see
    /// [`Self::measured_to`] for what that changes in each mode.
    measure_to: MeasuredTo,
    /// Whether Ctrl (or Cmd) is held, in or out of a session: see
    /// [`Self::editing`] for when that turns the edit mode on.
    edit_key_held: bool,

    /// Whether the image export waits for a drag or a click, armed by
    /// Ctrl+Shift+C or the IMG button.
    pub export_armed: bool,
    /// The image export's drag, in its monitor's logical px. Not snapped:
    /// the image is the screen's own pixels.
    pub export_drag: DragState,

    pub help_visible: bool,
    /// When the start-up help overlay should begin fading.
    pub help_auto_hide_at: Option<Instant>,

    /// The discard being held, if any.
    hold: Option<Hold>,
    /// The prompt of a hold that ended before it confirmed, left up so that
    /// it can be read.
    prompt: Expiring<Destructive>,
    feedback: Expiring<String>,

    /// Set when the debug edge overlay should be drawn.
    pub debug_edges: bool,
    /// Transient edge-map preview shown after a sensitivity change.
    pub edge_preview_until: Option<Instant>,

    commands: Vec<Command>,
}

impl RulerState {
    pub fn new(sensitivity: f32, debug_edges: bool) -> Self {
        Self {
            mode: Mode::Crosshair,
            sensitivity,
            snap_distance: DEFAULT_SNAP_DISTANCE,
            color_radius: 0.0,
            session: false,
            annotations: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            moving: None,
            pointer: None,
            active_monitor: 0,
            snapped: None,
            drag: DragState::default(),
            container: None,
            sample: None,
            distance_anchor: None,
            anchor_measured_to: MeasuredTo::EdgesAndGuides,
            guide: None,
            measure_to: MeasuredTo::EdgesAndGuides,
            edit_key_held: false,
            export_armed: false,
            export_drag: DragState::default(),
            help_visible: true,
            help_auto_hide_at: Some(Instant::now() + HELP_AUTO_HIDE),
            hold: None,
            prompt: Expiring::new(),
            feedback: Expiring::new(),
            debug_edges,
            edge_preview_until: None,
            commands: Vec::new(),
        }
    }

    /// Drains queued side effects for the shell to perform.
    pub fn take_commands(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.commands)
    }

    fn push(&mut self, command: Command) {
        self.commands.push(command);
    }

    // ---------------------------------------------------------------- modes

    /// Switches mode, discarding any selection that does not carry over,
    /// and the guide being placed.
    pub fn set_mode(&mut self, mode: Mode) {
        self.cancel_hold();
        self.cancel_export();
        self.cancel_guide();
        if self.mode == mode {
            return;
        }
        self.mode = mode;

        if !mode.is_rect_selection() {
            self.drag.clear();
        }
        // The snapped point is recomputed from the cursor once per frame, but a
        // keyboard mode switch lands *after* that pass and before the overlay is
        // painted. Clearing here stops a marker left over from the mode being
        // left showing for a frame in one that never snaps.
        if !mode.snaps() {
            self.snapped = None;
        }
        if mode != Mode::Container {
            self.container = None;
        }
        if mode != Mode::ColorPicker {
            self.sample = None;
        }
        if mode != Mode::Distance {
            self.distance_anchor = None;
        }
    }

    // ------------------------------------------------------------ selection

    /// The rectangle the current mode is measuring, if any.
    pub fn active_rect(&self) -> Option<Rect> {
        match self.mode {
            Mode::RectDrag | Mode::ShrinkToFit => {
                self.drag.has_selection.then(|| self.drag.rect()).flatten()
            }
            Mode::Container => self.container,
            _ => None,
        }
    }

    /// The measurement text for the current mode, or empty when nothing is measured.
    pub fn measurement_text(&self, crosshair: Option<(f32, f32)>) -> String {
        match self.mode {
            Mode::ColorPicker => self
                .sample
                .as_ref()
                .map(|(_, s)| s.summary())
                .unwrap_or_default(),
            // Measured to where the endpoint would be placed: the snapped
            // point when the cursor is near an edge, not the raw cursor.
            Mode::Distance => match (self.distance_anchor, self.snapped.or(self.pointer)) {
                (Some(a), Some(b)) => format_distance_summary(a.x, a.y, b.x, b.y),
                _ => String::new(),
            },
            Mode::RectDrag | Mode::ShrinkToFit | Mode::Container => self
                .active_rect()
                .map(|r| format_size(r.width, r.height))
                .unwrap_or_default(),
            Mode::Crosshair => crosshair
                .map(|(w, h)| format_size(w, h))
                .unwrap_or_default(),
        }
    }

    // --------------------------------------------------------- annotations

    /// Records an annotation, at the end of the list.
    pub fn add_annotation(&mut self, annotation: Annotation) {
        let index = self.annotations.len();
        self.edit(Edit::Add { index, annotation });
    }

    /// Removes the annotation at `index`, which an undo puts back there, and
    /// returns it. `None`, changing nothing, when there is none there.
    pub fn remove_annotation(&mut self, index: usize) -> Option<Annotation> {
        let annotation = self.annotations.get(index)?.clone();
        self.edit(Edit::Remove {
            index,
            annotation: annotation.clone(),
        });
        Some(annotation)
    }

    /// A right-click at `point`: removes the annotation it hits, the most
    /// recently placed one when several do, and says so. Ignored, returning
    /// false, outside [`Self::can_edit`] or on no annotation.
    pub fn remove_at(&mut self, point: Point) -> bool {
        if !self.can_edit() {
            return false;
        }
        let Some(removed) = self
            .hit_annotation(point)
            .and_then(|index| self.remove_annotation(index))
        else {
            return false;
        };
        self.show_feedback(&format!(
            "{} removed — Ctrl+Z to restore",
            removed.kind.export_title()
        ));
        true
    }

    /// The index of the annotation `point` hits, the most recently placed
    /// one when several do: what a right-click there removes.
    pub fn hit_annotation(&self, point: Point) -> Option<usize> {
        hit::topmost_hit(&self.annotations, point)
    }

    /// [`Self::hit_annotation`], with the part of it `point` hits: what a
    /// drag there in the edit mode moves.
    pub fn grip_at(&self, point: Point) -> Option<(usize, Grip)> {
        hit::topmost_grip(&self.annotations, point)
    }

    // --------------------------------------------------------------- moves

    /// A left press at `point` in the edit mode: starts moving the part of
    /// the annotation it grabs ([`Self::grip_at`]). Ignored, returning false,
    /// outside [`Self::can_edit`], on no annotation, or on a part that moves
    /// nothing, a distance's connector.
    pub fn start_move(&mut self, point: Point) -> bool {
        if !self.can_edit() {
            return false;
        }
        let Some((index, grip)) = self.grip_at(point).filter(|(_, grip)| grip.moves()) else {
            return false;
        };
        self.moving = Some(Moving {
            index,
            grip,
            grip_now: grip,
            before: self.annotations[index].clone(),
            travelled: false,
        });
        true
    }

    /// The move in progress, if any.
    pub fn moving(&self) -> Option<&Moving> {
        self.moving.as_ref()
    }

    /// Draws the annotation being moved as `annotation`, with `grip_now`
    /// the part under the pointer on it, until the move ends. The pointer
    /// has travelled from then on. Ignored when no move is in progress, and
    /// for an annotation on another monitor: the moved part stays on its
    /// own.
    pub fn move_to(&mut self, annotation: Annotation, grip_now: Grip) {
        let Some(moving) = &mut self.moving else {
            return;
        };
        if annotation.at.monitor != moving.before.at.monitor {
            return;
        }
        moving.grip_now = grip_now;
        moving.travelled = true;
        replace(&mut self.annotations, moving.index, &annotation);
    }

    /// The left button came up on a move: records it as one edit, which
    /// undo takes back, when the pointer travelled and the annotation
    /// changed. A press and release without travel changes nothing. Nor does
    /// a rectangle left without area, not [`placeable`]: it is put back, and
    /// says so. Returns whether an edit was recorded.
    pub fn finish_move(&mut self) -> bool {
        let Some(moving) = self.moving.take() else {
            return false;
        };
        let after = self.annotations.get(moving.index).cloned();
        let too_small = after.as_ref().is_some_and(|after| !after.placeable());
        if too_small {
            self.show_feedback("Rectangle too small — put back");
        }
        let changed = |after: &Annotation| moving.travelled && *after != moving.before;
        match after.filter(|after| changed(after) && !too_small) {
            Some(after) => {
                self.edit(Edit::Move {
                    index: moving.index,
                    before: moving.before,
                    after,
                });
                true
            }
            None => {
                replace(&mut self.annotations, moving.index, &moving.before);
                false
            }
        }
    }

    /// Ends a move in progress without recording it, and puts the annotation
    /// back as it was at the press: Esc, or anything that takes the press
    /// over. Returns whether a move was in progress.
    pub fn cancel_move(&mut self) -> bool {
        let Some(moving) = self.moving.take() else {
            return false;
        };
        replace(&mut self.annotations, moving.index, &moving.before);
        true
    }

    /// What a move measures to: guides only while Shift is held, whatever
    /// the current mode, as each annotation is measured as its own mode
    /// measures it. Guides only is only ever on in a session.
    pub fn move_measured_to(&self) -> MeasuredTo {
        self.measure_to
    }

    /// Makes `edit` as a new step of the history, which clears what was
    /// undone: redoing it would replay edits made to another list. A move
    /// in progress is cancelled first, so that the edit applies to the list
    /// as the history knows it.
    fn edit(&mut self, edit: Edit) {
        self.cancel_move();
        edit.apply(&mut self.annotations);
        self.undo_stack.push(edit);
        self.redo_stack.clear();
        self.edited();
    }

    /// Undoes the last edit: takes a placed annotation away, puts a removed
    /// one back at its place, or a moved one back where it was. Returns false
    /// when there is nothing to undo. A move in progress is cancelled first,
    /// as for a new edit.
    pub fn undo(&mut self) -> bool {
        self.cancel_move();
        let Some(edit) = self.undo_stack.pop() else {
            return false;
        };
        edit.revert(&mut self.annotations);
        self.redo_stack.push(edit);
        self.edited();
        true
    }

    /// Redoes the last undone edit. Returns false when there is nothing to
    /// redo. A move in progress is cancelled first, as for a new edit.
    pub fn redo(&mut self) -> bool {
        self.cancel_move();
        let Some(edit) = self.redo_stack.pop() else {
            return false;
        };
        edit.apply(&mut self.annotations);
        self.undo_stack.push(edit);
        self.edited();
        true
    }

    /// What follows any change to the annotations, made, undone or redone:
    /// it ends a hold or prompt, which was about the annotations as they
    /// were, and the image export when it leaves nothing to export.
    fn edited(&mut self) {
        self.cancel_hold();
        if self.annotations.is_empty() {
            self.cancel_export();
        }
    }

    /// Renders every annotation as a Markdown list. When the annotations
    /// span several monitors, each line names its monitor, since the
    /// coordinates are monitor-local:
    ///
    /// ```text
    /// - Rectangle @ (12, 34) on monitor 2: 100 × 50 px
    /// - Distance on monitor 1: A(5, 6) → B(105, 6) — 100 px
    /// - Vertical guide at x = 412 px on monitor 2
    /// - Crosshair @ (60, 30) on monitor 2: 372 × 48 px (guides only)
    /// - 372 px between vertical guides at x = 40 and x = 412 on monitor 2
    /// ```
    ///
    /// A measurement taken to guides only ends with ` (guides only)`. The
    /// distances between neighbouring guides come last, after what was
    /// placed: they are not placed but follow from the guides, and in
    /// [`Self::guide_pairs`]'s order, by position, a rhythm reads as a
    /// sequence.
    pub fn annotations_markdown(&self) -> String {
        let spans_monitors = self
            .annotations
            .windows(2)
            .any(|w| w[0].at.monitor != w[1].at.monitor);
        // Numbered from 1 in capture order: by top edge, then by left edge.
        let on_monitor = |monitor: usize| {
            if spans_monitors {
                format!(" on monitor {}", monitor + 1)
            } else {
                String::new()
            }
        };
        let placed = self.annotations.iter().map(|annotation| {
            let title = annotation.kind.export_title();
            let measurement = annotation.measurement_text();
            let monitor = on_monitor(annotation.at.monitor);
            let how = annotation.kind.measured_to().markdown_suffix();
            match annotation.kind {
                // A guide is only a position, which its measurement is.
                AnnotationKind::Guide { .. } => {
                    format!("- {title} at {measurement} px{monitor}")
                }
                // A distance already names both endpoints, so prefixing it
                // with a single anchor coordinate would be redundant.
                AnnotationKind::Distance { .. } => {
                    format!("- {title}{monitor}: {measurement}{how}")
                }
                _ => {
                    let (x, y) = (annotation.at.x.round(), annotation.at.y.round());
                    format!("- {title} @ ({x}, {y}){monitor}: {measurement}{how}")
                }
            }
        });
        let pairs = self
            .guide_pairs()
            .into_iter()
            .map(|pair| pair.markdown(&on_monitor(pair.monitor)));
        placed.chain(pairs).collect::<Vec<_>>().join("\n")
    }

    /// Copies all annotations as Markdown, then quits, as a quick-mode copy
    /// does. With no annotations it only says so, and the session stays open.
    pub fn copy_annotations(&mut self) {
        let markdown = self.annotations_markdown();
        if markdown.is_empty() {
            self.show_feedback("No annotations to copy");
            return;
        }
        self.push(Command::CopyTextAndQuit(markdown));
    }

    // ------------------------------------------------------------- session

    /// Enters session mode and says so: Tab and the SESSION button from quick
    /// mode, and G, since a guide is an annotation.
    pub fn enter_session(&mut self) {
        if self.session {
            return;
        }
        self.set_session(true);
        self.show_feedback("Session mode: measurements stay on screen");
    }

    /// Enters or leaves session mode. Leaving discards the annotations, the
    /// work in progress and the session's feedback message, which would
    /// otherwise outlive the session it was about.
    pub fn set_session(&mut self, enabled: bool) {
        if self.session == enabled {
            return;
        }
        self.session = enabled;
        if !enabled {
            self.moving = None;
            self.annotations.clear();
            self.undo_stack.clear();
            self.redo_stack.clear();
            self.cancel_export();
            // Half-placed work too, or it could be committed as a stale
            // annotation after re-entering the session.
            self.drag.clear();
            self.distance_anchor = None;
            self.guide = None;
            self.measure_to = MeasuredTo::EdgesAndGuides;
            self.feedback.clear();
        }
        self.cancel_hold();
    }

    /// True when leaving session mode would throw away placed annotations.
    fn has_work_to_lose(&self) -> bool {
        self.session && !self.annotations.is_empty()
    }

    /// Runs a destructive action at once, or starts holding it when it would
    /// discard annotations. The hold confirms in [`Self::advance_hold`] once
    /// held long enough, and [`Self::release_destructive`] ends it.
    pub fn request_destructive(&mut self, action: Destructive) {
        self.request_destructive_at(action, Instant::now());
    }

    /// [`Self::request_destructive`], for a press at `now`.
    fn request_destructive_at(&mut self, action: Destructive, now: Instant) {
        if !self.has_work_to_lose() {
            self.cancel_hold();
            self.perform_destructive(action);
            return;
        }
        // Every press starts the hold afresh, so two short presses never add
        // up to a long one. A different action takes the hold over.
        self.start_hold(action, now);
    }

    /// Quits at once, or starts or continues a hold by close requests when
    /// that would discard annotations: the window manager asked to close a
    /// window, as a held Alt+F4 does over and over on some systems.
    pub fn request_close(&mut self) {
        self.request_close_at(Instant::now());
    }

    /// [`Self::request_close`], for a close request at `now`.
    fn request_close_at(&mut self, now: Instant) {
        match &mut self.hold {
            Some(hold)
                if hold.action == Destructive::Close
                    && now.saturating_duration_since(hold.last_close) <= CLOSE_HOLD_GAP =>
            {
                hold.last_close = now;
            }
            // Nothing to lose, no hold, a close hold that has lapsed, or
            // another action's: as any other press.
            _ => self.request_destructive_at(Destructive::Close, now),
        }
    }

    /// Starts holding `action` from `now`, in place of any hold or prompt.
    fn start_hold(&mut self, action: Destructive, now: Instant) {
        self.prompt.clear();
        self.hold = Some(Hold {
            action,
            since: now,
            last_close: now,
            seen_full: false,
        });
    }

    /// Ends the hold, if any, without confirming it: its key or button was
    /// let go. Its prompt stays up a while, so that a tap still says what
    /// holding would do.
    pub fn release_destructive(&mut self) {
        if let Some(hold) = self.hold.take() {
            self.prompt.set(hold.action, PROMPT_DURATION);
        }
    }

    /// Confirms the hold on the frame after the one that finds it full, and
    /// ends a hold by close requests once they have stopped coming. Called
    /// on every frame while [`Self::holding`].
    ///
    /// The prompt left up when a close hold lapses expires on real time, not
    /// on `now`.
    pub fn advance_hold(&mut self, now: Instant) {
        let Some(hold) = &mut self.hold else {
            return;
        };
        let close_stopped = hold.action == Destructive::Close
            && now.saturating_duration_since(hold.last_close) > CLOSE_HOLD_GAP;
        if close_stopped {
            self.release_destructive();
        } else if hold.seen_full {
            let action = hold.action;
            self.cancel_hold();
            self.perform_destructive(action);
        } else if hold.is_full(now) {
            hold.seen_full = true;
        }
    }

    /// Whether a discard is being held, so frames must keep coming to
    /// confirm it.
    pub fn holding(&self) -> bool {
        self.hold.is_some()
    }

    /// How much of the hold has been held, from 0.0 to 1.0, for the bar
    /// that fills in the prompt. 0.0 when nothing is held. A close hold's bar
    /// stops at its latest close request, so it stops when the user lets go.
    pub fn hold_progress(&self, now: Instant) -> f32 {
        self.hold.map_or(0.0, |hold| {
            (hold.held(now).as_secs_f32() / HOLD_TO_CONFIRM.as_secs_f32()).min(1.0)
        })
    }

    fn perform_destructive(&mut self, action: Destructive) {
        match action {
            Destructive::ToggleSession | Destructive::SessionButton => self.set_session(false),
            Destructive::Escape => {
                if self.session {
                    self.set_session(false);
                } else {
                    self.push(Command::Quit);
                }
            }
            Destructive::Quit | Destructive::Close => self.push(Command::Quit),
        }
    }

    /// Ends the hold, if any, without confirming it, and takes its prompt
    /// down: whatever happened instead made it moot.
    pub fn cancel_hold(&mut self) {
        self.hold = None;
        self.prompt.clear();
    }

    /// The discard prompt to display: the held action's, or else the one a
    /// hold left up, while unexpired.
    pub fn destructive_prompt(&mut self) -> Option<&'static str> {
        match self.hold {
            Some(hold) => Some(hold.action.prompt()),
            None => self.prompt.get().map(|action| action.prompt()),
        }
    }

    pub fn show_feedback(&mut self, message: &str) {
        self.feedback.set(message.to_string(), FEEDBACK_DURATION);
    }

    /// The transient feedback message to display, if unexpired.
    pub fn feedback_message(&mut self) -> Option<String> {
        self.feedback.get().cloned()
    }

    // -------------------------------------------------------------- export

    /// Arms the image export, in a session with at least one annotation.
    /// Without an annotation, it says so instead. A half-placed distance is
    /// dropped: the armed export hides it, and a later Z would clear it
    /// instead of undoing. The guide being placed is dropped too: the next
    /// click is the export's.
    fn arm_export(&mut self) {
        if !self.session {
            return;
        }
        if self.annotations.is_empty() {
            self.show_feedback("Place an annotation before exporting");
            return;
        }
        self.export_armed = true;
        self.export_drag.clear();
        self.distance_anchor = None;
        self.cancel_guide();
    }

    /// Disarms the export when armed, and arms it otherwise, as Ctrl+Shift+C
    /// and the IMG button do. It also ends a hold or prompt, as placing does.
    pub fn toggle_export(&mut self) {
        self.cancel_hold();
        if self.export_armed {
            self.cancel_export();
        } else {
            self.arm_export();
        }
    }

    pub fn cancel_export(&mut self) {
        self.export_armed = false;
        self.export_drag.clear();
    }

    /// Requests an image of the dragged export region, then disarms. A drag
    /// under 1 px wide or high counts as a click: it requests `screen`, the
    /// whole screen it is on.
    pub fn finish_export(&mut self, screen: Rect) {
        let Some(dragged) = self.export_drag.rect() else {
            self.cancel_export();
            return;
        };
        if dragged.width < 1.0 || dragged.height < 1.0 {
            self.export_region(screen);
        } else {
            self.export_region(dragged);
        }
    }

    /// Requests an image of `rect` and disarms: a dragged region, through
    /// [`Self::finish_export`], or the whole screen under a click.
    pub fn export_region(&mut self, rect: Rect) {
        self.push(Command::CopyImageAndQuit(rect));
        self.cancel_export();
    }

    // -------------------------------------------------------------- guides

    /// G and the Guide button: starts placing a guide, vertical first, or,
    /// while one is placed, turns it between vertical and horizontal.
    ///
    /// A guide is an annotation, so from quick mode this enters the session
    /// first, which has nothing to discard then. Starting also disarms the
    /// image export and drops a half-placed distance, as arming the export
    /// does: the next click is the guide's. It ends a hold or prompt too.
    pub fn start_or_turn_guide(&mut self) {
        self.cancel_hold();
        if let Some(guide) = &mut self.guide {
            // The shell then snaps it again, on its new axis.
            guide.orientation = guide.orientation.turned();
            return;
        }
        self.enter_session();
        self.cancel_export();
        self.distance_anchor = None;
        self.guide = Some(GuidePlacement {
            orientation: Orientation::Vertical,
            at: self.pointer,
            snapped: false,
        });
    }

    /// Places the guide being placed where its preview is, when that is on
    /// `monitor`, the one clicked, and ends the placement. Does nothing when
    /// no guide is being placed or its preview is elsewhere.
    pub fn place_guide(&mut self, monitor: usize) {
        let Some(guide) = self.guide else {
            return;
        };
        let Some(at) = guide.at.filter(|at| at.monitor == monitor) else {
            return;
        };
        self.guide = None;
        self.add_annotation(Annotation {
            at,
            kind: AnnotationKind::Guide {
                orientation: guide.orientation,
            },
        });
    }

    /// Stops placing a guide, placing nothing: Esc, a mode switch, leaving
    /// the session or arming the image export.
    pub fn cancel_guide(&mut self) {
        self.guide = None;
    }

    /// The placed guides, in the order they were placed.
    pub fn guides(&self) -> Vec<Guide> {
        self.annotations
            .iter()
            .filter_map(|annotation| match annotation.kind {
                AnnotationKind::Guide { orientation } => Some(Guide {
                    monitor: annotation.at.monitor,
                    orientation,
                    position: orientation.position(annotation.at),
                }),
                _ => None,
            })
            .collect()
    }

    /// Every pair of neighbouring parallel guides, by monitor, vertical
    /// guides first, then by position. Guides at the same position count as
    /// one: there is no distance between them to show.
    pub fn guide_pairs(&self) -> Vec<GuidePair> {
        let mut guides = self.guides();
        guides.sort_by(|a, b| {
            let key = |g: &Guide| (g.monitor, g.orientation == Orientation::Horizontal);
            key(a).cmp(&key(b)).then(a.position.total_cmp(&b.position))
        });
        guides.dedup();
        guides
            .windows(2)
            .filter(|w| w[0].monitor == w[1].monitor && w[0].orientation == w[1].orientation)
            .map(|w| GuidePair {
                monitor: w[0].monitor,
                orientation: w[0].orientation,
                from: w[0].position,
                to: w[1].position,
            })
            .collect()
    }

    // ------------------------------------------------- measuring to guides

    /// Shift went down: in a session, measure to guides only until it goes
    /// up. Outside a session there are no guides, so it does nothing.
    /// Returns whether that changed anything.
    pub fn hold_guides_only(&mut self) -> bool {
        let before = self.measure_to;
        if self.session {
            self.measure_to = MeasuredTo::GuidesOnly;
        }
        self.measure_to != before
    }

    /// Shift went up: measure to edges and guides again. Returns whether that
    /// changed anything.
    pub fn release_guides_only(&mut self) -> bool {
        let before = self.measure_to;
        self.measure_to = MeasuredTo::EdgesAndGuides;
        self.measure_to != before
    }

    /// What the current mode's measurement stops at. Guides only while Shift
    /// is held, in the modes that measure to edges: the crosshair, by its
    /// rays, and the modes that snap. The others find edges in their own way
    /// (container detection, shrink-to-fit) or none (the colour picker), so
    /// Shift changes nothing there.
    pub fn measured_to(&self) -> MeasuredTo {
        if self.mode == Mode::Crosshair || self.mode.snaps() {
            self.measure_to
        } else {
            MeasuredTo::EdgesAndGuides
        }
    }

    /// Places point A of a distance, or drops it with `None`, recording
    /// whether it was taken to guides only.
    pub fn set_distance_anchor(&mut self, anchor: Option<Point>) {
        self.distance_anchor = anchor;
        self.anchor_measured_to = self.measured_to();
    }

    /// Starts a rectangle drag on `monitor` (see [`DragState::pressed`]),
    /// recording whether its start corner was taken to guides only.
    pub fn start_drag(&mut self, monitor: usize, start: (f32, f32), press: (f32, f32)) {
        self.drag = DragState {
            start_measured_to: self.measured_to(),
            ..DragState::pressed(monitor, start, press)
        };
    }

    /// What a distance from the anchor to a point placed now is measured
    /// to: guides only when point A was taken with Shift held, and point B
    /// is now.
    pub fn distance_measured_to(&self) -> MeasuredTo {
        self.anchor_measured_to.both(self.measured_to())
    }

    /// What a rectangle from the drag's start to a corner placed now is
    /// measured to: guides only when Shift was held at the press, and is
    /// now. A rectangle not dragged, such as a container, is never guides
    /// only, as [`Self::measured_to`] says for its mode.
    pub fn rect_measured_to(&self) -> MeasuredTo {
        self.drag.start_measured_to.both(self.measured_to())
    }

    /// The window lost the focus, and with it the releases of the keys held
    /// down: ends a hold, guides only and the edit mode.
    pub fn focus_lost(&mut self) {
        self.release_destructive();
        self.release_guides_only();
        self.release_edit_key();
    }

    // ------------------------------------------------------------ edit mode

    /// Ctrl or Cmd went down. Tracked in quick mode too, unlike Shift: the
    /// key is still down when a session starts, and [`Self::editing`]
    /// decides what it does. Returns whether that changed anything.
    pub fn press_edit_key(&mut self) -> bool {
        let changed = !self.edit_key_held;
        self.edit_key_held = true;
        changed
    }

    /// Ctrl or Cmd went up. Returns whether that changed anything.
    pub fn release_edit_key(&mut self) -> bool {
        let changed = self.edit_key_held;
        self.edit_key_held = false;
        changed
    }

    /// Whether the placed annotations can be edited now: in a session, with
    /// no guide being placed, no image export armed and no distance half
    /// placed, as each of these takes the next click over, and no move in
    /// progress, which finishes first. A half-placed distance would also
    /// hide in the edit mode, and the first undo after a removal would drop
    /// it instead of restoring the annotation.
    pub fn can_edit(&self) -> bool {
        self.session
            && self.guide.is_none()
            && !self.export_armed
            && self.distance_anchor.is_none()
            && self.moving.is_none()
    }

    /// Whether the edit mode is on: Ctrl or Cmd held while
    /// [`Self::can_edit`]. It hides the live measurement, shows the handles,
    /// and highlights the annotation a right-click would remove and a drag
    /// would move. The shell also keeps it off while a left press is in
    /// progress, which this state does not see in every mode.
    pub fn editing(&self) -> bool {
        self.edit_key_held && self.can_edit()
    }

    // ------------------------------------------------------------ controls

    /// Sets sensitivity and schedules a re-analysis when it actually changed.
    ///
    /// Also arms the edge-map preview: this is the one place the threshold
    /// moves, so it is the one place that decides the flash should happen,
    /// whether the change came from the slider or the wheel.
    pub fn set_sensitivity(&mut self, value: f32) {
        let clamped = value.clamp(0.0, SENSITIVITY_MAX);
        if (clamped - self.sensitivity).abs() < 0.01 {
            return;
        }
        self.sensitivity = clamped;
        self.edge_preview_until = Some(Instant::now() + EDGE_PREVIEW);
        // One queued re-analysis covers any number of changes: it reads the
        // latest sensitivity, so a slider drag must not queue one per step.
        if !self.commands.contains(&Command::Recompute) {
            self.push(Command::Recompute);
        }
    }

    pub fn set_snap_distance(&mut self, value: f32) {
        self.snap_distance = value.clamp(0.0, SNAP_DISTANCE_MAX);
    }

    pub fn set_color_radius(&mut self, value: f32) {
        self.color_radius = value.clamp(0.0, COLOR_RADIUS_MAX);
    }

    /// Current value behind a dial, as its panel slider shows it.
    pub fn control_value(&self, control: Control) -> f32 {
        match control {
            Control::Sensitivity => self.sensitivity,
            Control::SnapDistance => self.snap_distance,
            Control::ColorRadius => self.color_radius,
        }
    }

    /// Writes back a dial, clamped to that dial's own range.
    pub fn set_control_value(&mut self, control: Control, value: f32) {
        match control {
            Control::Sensitivity => self.set_sensitivity(value),
            Control::SnapDistance => self.set_snap_distance(value),
            Control::ColorRadius => self.set_color_radius(value),
        }
    }

    /// The dials the panel shows, in order, and the wheel drives the first
    /// of: the current mode's, or [`GUIDE_CONTROLS`] while a guide is placed.
    pub fn controls(&self) -> &'static [Control] {
        if self.guide.is_some() {
            GUIDE_CONTROLS
        } else {
            self.mode.controls()
        }
    }

    /// Applies a scroll gesture to the first dial of [`Self::controls`]: the
    /// current mode's primary control, or the snap distance while a guide is
    /// placed.
    ///
    /// One wheel notch is one step, so the dial responds without having to aim
    /// at the panel. Only the first dial is reachable this way: the wheel has
    /// no second axis to spend, and a modifier-plus-wheel gesture to reach the
    /// rest would be undiscoverable. The panel shows every dial, so nothing is
    /// unreachable — just slower to get at.
    pub fn adjust_by_wheel(&mut self, notches: f32) {
        if notches == 0.0 {
            return;
        }
        // `GUIDE_CONTROLS` and every mode's list have at least one dial.
        let control = self.controls()[0];
        self.set_control_value(control, self.control_value(control) + notches);
    }

    // --------------------------------------------------------------- quick

    /// Copies the current measurement and quits, the "measure and go" flow.
    pub fn copy_and_quit(&mut self, crosshair: Option<(f32, f32)>) {
        let text = self.measurement_text(crosshair);
        if text.is_empty() {
            return;
        }
        self.push(Command::CopyTextAndQuit(text));
    }

    /// Toggles the shortcut overlay, cancelling any pending auto-hide.
    pub fn toggle_help(&mut self) {
        self.help_visible = !self.help_visible;
        self.help_auto_hide_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> RulerState {
        RulerState::new(85.0, false)
    }

    fn point(x: f32, y: f32) -> Point {
        Point { monitor: 0, x, y }
    }

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// Runs the frame timer from `t0` to `t0 + for_ms`: a frame every
    /// 16 ms, as the app's.
    fn frames(s: &mut RulerState, t0: Instant, for_ms: u64) {
        for millis in (16..=for_ms).step_by(16) {
            s.advance_hold(t0 + ms(millis));
        }
    }

    /// A session with an annotation, so that a destructive action has to be
    /// held.
    fn session_with_work() -> RulerState {
        let mut s = state();
        s.set_session(true);
        s.add_annotation(Annotation::test_rect(0.0, 0.0, 10.0, 10.0));
        s
    }

    #[test]
    fn mode_indices_match_the_number_key_shortcuts() {
        assert_eq!(Mode::Crosshair.index(), 0);
        assert_eq!(Mode::Distance.index(), 5);
        assert_eq!(Mode::from_index(0), Some(Mode::Crosshair));
        assert_eq!(Mode::from_index(5), Some(Mode::Distance));
        assert_eq!(Mode::from_index(6), None);
        for (i, mode) in Mode::ALL.iter().enumerate() {
            assert_eq!(mode.index(), i);
        }
    }

    #[test]
    fn number_keys_select_modes_by_digit() {
        assert_eq!(Mode::from_digit(1), Some(Mode::Crosshair));
        assert_eq!(Mode::from_digit(6), Some(Mode::Distance));
        assert_eq!(Mode::from_digit(0), None, "there is no mode 0");
        assert_eq!(Mode::from_digit(MODE_COUNT + 1), None);
        for mode in Mode::ALL {
            assert_eq!(Mode::from_digit(mode.digit()), Some(mode), "{mode:?}");
        }
    }

    #[test]
    fn every_mode_declares_usable_controls() {
        for mode in Mode::ALL {
            let controls = mode.controls();
            assert!(!controls.is_empty(), "{mode:?} has no dial at all");

            let mut seen = Vec::new();
            for control in controls {
                assert!(
                    !seen.contains(control),
                    "{mode:?} lists {control:?} twice, so two sliders would fight \
                     over one value",
                );
                seen.push(*control);
            }
        }
    }

    #[test]
    fn every_snapping_mode_can_reach_both_dials_snapping_depends_on() {
        // Snapping needs two things the user can get wrong: a radius, and an
        // edge map coarse enough to have found the edge. Offering only one of
        // them strands the mode — point distance shipped with exactly that,
        // snapping against a sensitivity it had no way to raise.
        for mode in Mode::ALL.into_iter().filter(|mode| mode.snaps()) {
            let controls = mode.controls();
            assert_eq!(
                controls.first(),
                Some(&Control::SnapDistance),
                "{mode:?} snaps, so the wheel should drive its snap radius",
            );
            assert!(
                controls.contains(&Control::Sensitivity),
                "{mode:?} snaps against the edge map but cannot tune it: {controls:?}",
            );
        }
    }

    #[test]
    fn point_distance_can_adjust_the_snapping_it_actually_uses() {
        // Regression: distance mode snapped the cursor using `snap_distance`,
        // while both the panel slider and the wheel edited sensitivity.
        let mut s = state();
        s.set_mode(Mode::Distance);
        assert!(Mode::Distance.snaps());

        s.adjust_by_wheel(-4.0);
        assert_eq!(s.snap_distance, DEFAULT_SNAP_DISTANCE - 4.0);
        assert_eq!(s.sensitivity, 85.0, "the wheel drives only the first dial");

        // ...but sensitivity is still on the panel, so it is reachable.
        s.set_control_value(Control::Sensitivity, 30.0);
        assert_eq!(s.sensitivity, 30.0);
    }

    #[test]
    fn shrink_to_fit_leaves_the_edges_to_the_shrink() {
        // The shrink finds the content edges itself; snapping the drag corners
        // could only pull them inside the content first.
        assert!(!Mode::ShrinkToFit.snaps());
        assert_eq!(Mode::ShrinkToFit.primary_control(), Control::Sensitivity);
    }

    #[test]
    fn leaving_a_snapping_mode_drops_the_snapped_point() {
        // Regression: the snapped point outlived the mode that produced it for
        // one frame, because a keyboard mode switch lands after the pass that
        // recomputes it, and the marker was painted in between.
        let mut s = state();
        s.set_mode(Mode::RectDrag);
        s.snapped = Some(point(10.0, 10.0));

        s.set_mode(Mode::Crosshair);
        assert!(
            s.snapped.is_none(),
            "a non-snapping mode must not inherit it"
        );

        // Between two snapping modes it is still valid, so it survives.
        s.set_mode(Mode::RectDrag);
        s.snapped = Some(point(10.0, 10.0));
        s.set_mode(Mode::Distance);
        assert!(s.snapped.is_some());
    }

    #[test]
    fn the_wheel_drives_the_primary_dial_and_writes_reach_the_named_one() {
        let mut s = state();
        s.sensitivity = 40.0;
        s.snap_distance = 12.0;
        s.color_radius = 6.0;

        for (mode, expected) in [
            (Mode::Crosshair, 40.0),
            (Mode::RectDrag, 12.0),
            (Mode::Container, 40.0),
            (Mode::ShrinkToFit, 40.0),
            (Mode::ColorPicker, 6.0),
            (Mode::Distance, 12.0),
        ] {
            s.set_mode(mode);
            let primary = mode.primary_control();
            assert_eq!(s.control_value(primary), expected, "{mode:?}");
        }

        // A write lands on the named dial, clamped to that dial's own range.
        s.set_mode(Mode::ColorPicker);
        s.set_control_value(Control::ColorRadius, COLOR_RADIUS_MAX + 10.0);
        assert_eq!(s.color_radius, COLOR_RADIUS_MAX);
        assert_eq!(s.snap_distance, 12.0, "other dials must not move");
    }

    #[test]
    fn switching_mode_drops_only_the_state_that_cannot_carry_over() {
        let mut s = state();
        s.container = Some(Rect {
            monitor: 0,
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        });
        s.distance_anchor = Some(point(1.0, 2.0));
        s.drag.has_selection = true;

        s.set_mode(Mode::RectDrag);
        assert!(s.container.is_none(), "container selection should clear");
        assert!(s.distance_anchor.is_none(), "distance anchor should clear");
        assert!(
            s.drag.has_selection,
            "rect selection carries into a rect mode"
        );

        // Shrink-to-fit is also a rect mode, so the selection survives.
        s.set_mode(Mode::ShrinkToFit);
        assert!(s.drag.has_selection);

        s.set_mode(Mode::Crosshair);
        assert!(!s.drag.has_selection, "rect selection should clear");
    }

    #[test]
    fn sizes_print_as_whole_pixels_and_distances_to_at_most_one_decimal() {
        assert_eq!(format_size(120.0, 40.0), "120 × 40 px");
        assert_eq!(format_size(-120.4, 40.6), "120 × 41 px");
        assert_eq!(format_distance(10.0), "10 px");
        assert_eq!(format_distance(10.25), "10.3 px");
        assert_eq!(format_distance(10.04), "10 px");
    }

    #[test]
    fn the_breakdown_is_judged_on_the_deltas_it_prints() {
        // 8.1 prints as 8, which is not past the threshold.
        assert!(!shows_delta_breakdown(8.1, 20.0));
        assert!(!format_distance_summary(0.0, 0.0, 8.1, 20.0).contains('\u{0394}'));
        assert!(shows_delta_breakdown(-8.6, 20.0));
        assert!(format_distance_summary(0.0, 0.0, -8.6, 20.0).contains("\u{0394}x=9"));
    }

    #[test]
    fn distance_summary_adds_a_breakdown_only_when_diagonal() {
        // Nearly horizontal: dy is below the threshold, so no breakdown.
        let flat = format_distance_summary(0.0, 0.0, 100.0, 4.0);
        assert!(flat.starts_with("A(0, 0) → B(100, 4) — "), "{flat}");
        assert!(!flat.contains('Δ'), "{flat}");

        let diagonal = format_distance_summary(0.0, 0.0, 100.0, 50.0);
        assert!(diagonal.contains("(Δx=100, Δy=50)"), "{diagonal}");
    }

    #[test]
    fn undo_and_redo_walk_the_annotation_history() {
        let mut s = state();
        s.add_annotation(Annotation::test_rect(0.0, 0.0, 10.0, 10.0));
        s.add_annotation(Annotation::test_rect(5.0, 5.0, 20.0, 20.0));
        assert_eq!(s.annotations.len(), 2);

        assert!(s.undo());
        assert_eq!(s.annotations.len(), 1);
        assert!(s.redo());
        assert_eq!(s.annotations.len(), 2);

        // Nothing left to redo.
        assert!(!s.redo());
        assert_eq!(s.annotations.len(), 2);
    }

    #[test]
    fn placing_a_new_annotation_discards_the_redo_stack() {
        let mut s = state();
        s.add_annotation(Annotation::test_rect(0.0, 0.0, 10.0, 10.0));
        assert!(s.undo());
        s.add_annotation(Annotation::test_rect(1.0, 1.0, 5.0, 5.0));

        assert!(!s.redo(), "redo should not resurrect a discarded branch");
        assert_eq!(s.annotations.len(), 1);
    }

    #[test]
    fn undo_ends_a_hold() {
        let mut s = session_with_work();
        s.request_destructive(Destructive::ToggleSession);

        assert!(s.undo());
        assert_eq!(s.destructive_prompt(), None);
        assert!(s.session);
    }

    #[test]
    fn redo_ends_a_hold() {
        let mut s = session_with_work();
        s.add_annotation(Annotation::test_rect(5.0, 5.0, 20.0, 20.0));
        assert!(s.undo());
        s.request_destructive(Destructive::ToggleSession);

        assert!(s.redo());
        assert_eq!(s.destructive_prompt(), None);
        assert!(s.session);
    }

    #[test]
    fn a_redo_with_nothing_to_redo_keeps_the_hold_going() {
        // Nothing changed, so the hold is still about the same annotations.
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::ToggleSession, t0);

        assert!(!s.redo());
        frames(&mut s, t0, 1100);
        assert!(!s.session);
    }

    #[test]
    fn undo_on_an_empty_history_is_a_no_op() {
        let mut s = state();
        assert!(!s.undo());
        assert!(!s.redo());
    }

    #[test]
    fn markdown_export_lists_each_annotation_with_its_anchor() {
        let mut s = state();
        s.add_annotation(Annotation::test_rect(12.0, 34.0, 100.0, 50.0));
        s.add_annotation(Annotation {
            at: point(5.0, 6.0),
            kind: AnnotationKind::Distance {
                to_x: 105.0,
                to_y: 6.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        });

        let markdown = s.annotations_markdown();
        let lines: Vec<&str> = markdown.lines().collect();
        assert_eq!(lines[0], "- Rectangle @ (12, 34): 100 × 50 px");
        // A distance names both endpoints itself, so it carries no anchor prefix.
        assert!(
            lines[1].starts_with("- Distance: A(5, 6) → B(105, 6)"),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn a_line_rectangle_exports_its_zero_side() {
        let mut s = state();
        s.add_annotation(Annotation::test_rect(0.0, 0.0, 200.0, 0.0));
        assert_eq!(s.annotations_markdown(), "- Rectangle @ (0, 0): 200 × 0 px");
    }

    #[test]
    fn markdown_export_names_the_monitor_when_annotations_span_several() {
        let mut s = state();
        s.add_annotation(Annotation::test_rect(12.0, 34.0, 100.0, 50.0));
        s.add_annotation(Annotation {
            at: Point {
                monitor: 1,
                x: 5.0,
                y: 6.0,
            },
            kind: AnnotationKind::Distance {
                to_x: 105.0,
                to_y: 6.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        });

        let markdown = s.annotations_markdown();
        let lines: Vec<&str> = markdown.lines().collect();
        assert_eq!(lines[0], "- Rectangle @ (12, 34) on monitor 1: 100 × 50 px");
        assert!(
            lines[1].starts_with("- Distance on monitor 2: A(5, 6) → B(105, 6)"),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn markdown_export_on_one_monitor_does_not_name_it() {
        let mut s = state();
        for x in [0.0, 50.0] {
            let mut annotation = Annotation::test_rect(x, 0.0, 10.0, 10.0);
            annotation.at.monitor = 1;
            s.add_annotation(annotation);
        }

        let markdown = s.annotations_markdown();
        assert!(!markdown.contains("monitor"), "{markdown}");
    }

    #[test]
    fn markdown_export_numbers_monitors_by_index_not_by_order() {
        // Annotations come in placement order; the number must still be the
        // monitor's own, so that it matches the layout.
        let mut s = state();
        s.add_annotation(Annotation {
            at: Point {
                monitor: 2,
                x: 5.0,
                y: 6.0,
            },
            kind: AnnotationKind::Distance {
                to_x: 5.0,
                to_y: 56.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        });
        s.add_annotation(Annotation::test_rect(12.0, 34.0, 100.0, 50.0));

        let markdown = s.annotations_markdown();
        let lines: Vec<&str> = markdown.lines().collect();
        assert!(
            lines[0].starts_with("- Distance on monitor 3: A(5, 6) → B(5, 56)"),
            "{}",
            lines[0]
        );
        assert_eq!(lines[1], "- Rectangle @ (12, 34) on monitor 1: 100 × 50 px");
    }

    #[test]
    fn markdown_export_of_nothing_is_empty() {
        assert_eq!(state().annotations_markdown(), "");
    }

    #[test]
    fn colour_annotations_export_all_three_notations() {
        let mut s = state();
        s.add_annotation(Annotation {
            at: point(3.0, 4.0),
            kind: AnnotationKind::Color {
                sample: Sample::from_rgb(230, 25, 94),
                radius: 0.0,
            },
        });
        let markdown = s.annotations_markdown();
        assert!(markdown.contains("#E6195E"), "{markdown}");
        assert!(markdown.contains("rgb(230, 25, 94)"), "{markdown}");
        assert!(markdown.contains("hsl("), "{markdown}");
    }

    #[test]
    fn leaving_session_mode_with_annotations_needs_a_one_second_hold() {
        let mut s = session_with_work();
        let t0 = Instant::now();

        s.request_destructive_at(Destructive::ToggleSession, t0);
        assert_eq!(
            s.destructive_prompt(),
            Some("Hold Tab to discard annotations")
        );
        s.advance_hold(t0 + ms(999));
        assert!(s.session, "a hold short of a second discards nothing");

        // Full at one second; confirmed on the frame after.
        s.advance_hold(t0 + ms(1000));
        s.advance_hold(t0 + ms(1016));
        assert!(!s.session, "a one-second hold confirms");
        assert!(s.annotations.is_empty());
    }

    #[test]
    fn a_full_hold_waits_a_frame_before_it_confirms() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::ToggleSession, t0);

        s.advance_hold(t0 + ms(1000));
        assert!(s.session);
    }

    #[test]
    fn a_release_right_after_the_hold_fills_discards_nothing() {
        // Slint runs timers before queued input: a release that came before
        // the frame which found the hold full is handled after it.
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::ToggleSession, t0);

        s.advance_hold(t0 + ms(1000));
        s.release_destructive();
        s.advance_hold(t0 + ms(1016));

        assert!(s.session);
        assert_eq!(s.annotations.len(), 1);
    }

    #[test]
    fn letting_go_early_discards_nothing() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::Escape, t0);

        frames(&mut s, t0, 500);
        s.release_destructive();
        frames(&mut s, t0 + ms(500), 1500);

        assert!(s.session);
        assert_eq!(s.annotations.len(), 1);
    }

    #[test]
    fn letting_go_early_leaves_the_prompt_up_with_an_empty_bar() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::Escape, t0);

        s.release_destructive();

        assert_eq!(
            s.destructive_prompt(),
            Some("Hold Esc to discard annotations")
        );
        assert_eq!(s.hold_progress(t0 + ms(500)), 0.0, "nothing is held");
    }

    #[test]
    fn pressing_twice_does_not_confirm() {
        let mut s = session_with_work();
        let t0 = Instant::now();

        s.request_destructive_at(Destructive::ToggleSession, t0);
        s.release_destructive();
        s.request_destructive_at(Destructive::ToggleSession, t0 + ms(800));
        frames(&mut s, t0 + ms(800), 400);

        assert!(s.session, "the second press starts the hold afresh");
    }

    #[test]
    fn a_second_press_restarts_the_hold_even_without_a_release() {
        // A release can go missing; the next press must not then confirm a
        // hold nobody kept.
        let mut s = session_with_work();
        let t0 = Instant::now();

        s.request_destructive_at(Destructive::ToggleSession, t0);
        s.request_destructive_at(Destructive::ToggleSession, t0 + ms(800));
        frames(&mut s, t0 + ms(800), 400);

        assert!(s.session);
    }

    #[test]
    fn a_different_action_takes_the_hold_over_from_its_own_press() {
        let mut s = session_with_work();
        let t0 = Instant::now();

        s.request_destructive_at(Destructive::ToggleSession, t0);
        s.request_destructive_at(Destructive::Quit, t0 + ms(600));
        assert_eq!(
            s.destructive_prompt(),
            Some("Hold Q to discard annotations and quit")
        );

        // Past a second after the Tab, but not after the Q.
        frames(&mut s, t0 + ms(600), 600);
        assert!(s.session, "the Tab hold is gone");
        assert!(s.take_commands().is_empty());

        frames(&mut s, t0 + ms(1200), 500);
        assert!(s.take_commands().contains(&Command::Quit));
    }

    #[test]
    fn a_single_close_only_starts_a_hold_that_lapses() {
        let mut s = session_with_work();
        let t0 = Instant::now();

        s.request_close_at(t0);
        assert_eq!(
            s.destructive_prompt(),
            Some("Hold Q to discard annotations and quit")
        );
        frames(&mut s, t0, 500);

        assert!(s.take_commands().is_empty());
        assert!(!s.holding(), "the hold is gone");
        assert!(s.destructive_prompt().is_some(), "the prompt stays up");
    }

    #[test]
    fn a_close_burst_does_not_quit() {
        // Some docks send several close requests for one Quit.
        let mut s = session_with_work();
        let t0 = Instant::now();
        for millis in [0, 1, 2] {
            s.request_close_at(t0 + ms(millis));
        }

        frames(&mut s, t0, 1500);
        assert!(s.take_commands().is_empty());
        assert!(s.session);
    }

    #[test]
    fn a_held_close_fills_the_hold_and_quits() {
        // A held Alt+F4: one close, nothing through a 500 ms repeat delay,
        // then a close every 30 ms; a frame every 16 ms.
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_close_at(t0);

        let mut quit_at = None;
        for millis in 1..=2000 {
            let now = t0 + ms(millis);
            if millis >= 500 && (millis - 500) % 30 == 0 {
                s.request_close_at(now);
            }
            if millis % 16 == 0 {
                s.advance_hold(now);
            }
            if s.take_commands().contains(&Command::Quit) {
                quit_at = Some(millis);
                break;
            }
        }

        // The single close lapses during the repeat delay, so the hold runs
        // from the first repeat, at 500 ms. The close at 1520 ms is the first
        // a second after it, and the frame after it, at 1536 ms, confirms.
        assert_eq!(quit_at, Some(1536));
    }

    #[test]
    fn letting_go_of_a_held_close_before_the_bar_fills_does_not_quit() {
        // Closes every 30 ms up to 85% of the hold, then none: there is no
        // release, so only the missing requests can tell.
        let mut s = session_with_work();
        let t0 = Instant::now();
        for millis in (0..=850).step_by(30) {
            s.request_close_at(t0 + ms(millis));
        }

        frames(&mut s, t0, 2000);
        assert!(s.take_commands().is_empty());
        assert!(s.session);
    }

    #[test]
    fn a_close_hold_bar_stops_when_the_closes_stop() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        for millis in (0..=850).step_by(50) {
            s.request_close_at(t0 + ms(millis));
        }

        // Every frame until the hold lapses, 450 ms after the last close.
        for millis in (850..=1300).step_by(16) {
            let now = t0 + ms(millis);
            s.advance_hold(now);
            assert_eq!(s.hold_progress(now), 0.85, "at {millis} ms");
        }
    }

    #[test]
    fn a_close_request_a_second_into_the_hold_quits() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        for millis in (0..=1020).step_by(30) {
            s.request_close_at(t0 + ms(millis));
        }

        frames(&mut s, t0, 1100);
        assert!(s.take_commands().contains(&Command::Quit));
    }

    #[test]
    fn a_close_repeating_every_400_ms_still_fills_the_hold() {
        // The slowest key repeat Windows offers; a frame every 16 ms.
        let mut s = session_with_work();
        let t0 = Instant::now();
        for millis in 0..=1300 {
            let now = t0 + ms(millis);
            if millis % 400 == 0 {
                s.request_close_at(now);
            }
            if millis % 16 == 0 {
                s.advance_hold(now);
            }
        }

        assert!(s.take_commands().contains(&Command::Quit));
    }

    #[test]
    fn a_close_quits_at_once_when_nothing_would_be_lost() {
        let mut s = state();
        s.set_session(true);
        s.request_close_at(Instant::now());
        assert!(s.take_commands().contains(&Command::Quit));
    }

    #[test]
    fn placing_an_annotation_ends_a_hold() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::ToggleSession, t0);

        s.add_annotation(Annotation::test_rect(5.0, 5.0, 20.0, 20.0));
        assert_eq!(s.destructive_prompt(), None);
        frames(&mut s, t0, 1100);
        assert!(s.session);
        assert_eq!(s.annotations.len(), 2);
    }

    #[test]
    fn the_hold_progress_fills_over_the_hold() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        assert_eq!(s.hold_progress(t0), 0.0);

        s.request_destructive_at(Destructive::Quit, t0);
        assert_eq!(s.hold_progress(t0), 0.0);
        assert_eq!(s.hold_progress(t0 + ms(250)), 0.25);
        assert_eq!(s.hold_progress(t0 + ms(5000)), 1.0, "capped when full");
    }

    #[test]
    fn a_held_esc_leaves_the_session_without_quitting() {
        // Esc both leaves the session and quits: a confirmed hold must do
        // only the first.
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::Escape, t0);

        frames(&mut s, t0, 1100);
        assert!(!s.session);
        assert!(s.take_commands().is_empty());
    }

    #[test]
    fn a_confirmed_hold_leaves_no_prompt_behind() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::Quit, t0);

        frames(&mut s, t0, 1100);
        assert!(s.take_commands().contains(&Command::Quit));
        assert_eq!(s.destructive_prompt(), None);
        assert!(!s.holding());
    }

    #[test]
    fn no_action_is_held_when_nothing_would_be_lost() {
        let actions = [
            Destructive::ToggleSession,
            Destructive::SessionButton,
            Destructive::Escape,
            Destructive::Quit,
        ];
        for action in actions {
            let mut s = state();
            s.set_session(true);
            let t0 = Instant::now();
            s.request_destructive_at(action, t0);

            let quit = s.take_commands().contains(&Command::Quit);
            assert!(!s.session || quit, "{action:?} ran at once");
            assert_eq!(s.destructive_prompt(), None, "{action:?}");
            assert_eq!(s.hold_progress(t0), 0.0, "{action:?}");
        }
    }

    #[test]
    fn switching_mode_ends_a_hold() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::ToggleSession, t0);

        s.set_mode(Mode::Distance);
        assert_eq!(s.destructive_prompt(), None);
        frames(&mut s, t0, 1100);
        assert!(s.session);
    }

    #[test]
    fn undo_takes_down_the_prompt_a_hold_left_up() {
        let mut s = session_with_work();
        s.request_destructive_at(Destructive::Escape, Instant::now());
        s.release_destructive();
        assert!(s.destructive_prompt().is_some());

        assert!(s.undo());
        assert_eq!(s.destructive_prompt(), None);
    }

    #[test]
    fn the_prompt_a_hold_left_up_goes_once_it_expires() {
        // Set directly with no lifetime: `release_destructive` gives it
        // `PROMPT_DURATION` of real time, which a test would have to sleep.
        let mut s = session_with_work();
        s.prompt.set(Destructive::Escape, Duration::ZERO);

        assert_eq!(s.destructive_prompt(), None);
    }

    #[test]
    fn a_stopped_close_hold_ends_on_the_first_frame_after_a_stall() {
        // Closes come for 700 ms then stop. The first frame, after a long
        // stall, comes 510 ms after the last close: the hold must end.
        let mut s = session_with_work();
        let t0 = Instant::now();
        for millis in (0..=700).step_by(30) {
            s.request_close_at(t0 + ms(millis));
        }

        s.advance_hold(t0 + ms(1200));
        assert!(s.take_commands().is_empty());
        assert!(!s.holding(), "the hold is gone");
        assert_eq!(
            s.destructive_prompt(),
            Some("Hold Q to discard annotations and quit")
        );
    }

    #[test]
    fn close_requests_exactly_the_gap_apart_keep_the_hold_going() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_close_at(t0);
        s.request_close_at(t0 + CLOSE_HOLD_GAP);

        s.advance_hold(t0 + CLOSE_HOLD_GAP * 2);
        assert_eq!(
            s.hold_progress(t0 + CLOSE_HOLD_GAP * 2),
            0.45,
            "held from the first close to the second"
        );
    }

    #[test]
    fn a_close_after_a_lapse_starts_the_hold_afresh_without_a_frame_between() {
        // No frame ran to end the first hold: the second close must still
        // see it has lapsed.
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_close_at(t0);
        s.request_close_at(t0 + ms(500));

        assert_eq!(s.hold_progress(t0 + ms(500)), 0.0);
    }

    #[test]
    fn a_close_takes_the_hold_over_from_a_key() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::ToggleSession, t0);
        // Within `CLOSE_HOLD_GAP` of the Tab, which must not matter.
        s.request_close_at(t0 + ms(100));
        assert_eq!(
            s.destructive_prompt(),
            Some("Hold Q to discard annotations and quit")
        );

        // The close is held, repeating every 40 ms.
        let mut quit_at = None;
        for millis in (140..=2000).step_by(40) {
            let now = t0 + ms(millis);
            s.request_close_at(now);
            s.advance_hold(now);
            if s.take_commands().contains(&Command::Quit) {
                quit_at = Some(millis);
                break;
            }
        }

        assert!(s.session, "the Tab hold did not confirm");
        assert_eq!(
            quit_at,
            Some(1140),
            "on the frame after the close a second after the first"
        );
    }

    #[test]
    fn a_key_takes_the_hold_over_from_a_close() {
        // The key's hold has a release, so it does not lapse when closes
        // stop coming.
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_close_at(t0);
        s.request_destructive_at(Destructive::Quit, t0 + ms(100));
        assert_eq!(
            s.destructive_prompt(),
            Some("Hold Q to discard annotations and quit")
        );

        s.advance_hold(t0 + ms(1099));
        s.advance_hold(t0 + ms(1100));
        assert!(s.take_commands().is_empty());
        s.advance_hold(t0 + ms(1116));
        assert!(s.take_commands().contains(&Command::Quit));
    }

    #[test]
    fn destructive_actions_run_immediately_when_nothing_would_be_lost() {
        let mut s = state();
        s.request_destructive(Destructive::Quit);
        assert!(s.take_commands().contains(&Command::Quit));

        // In session mode but with no annotations, there is nothing to confirm.
        let mut s = state();
        s.set_session(true);
        s.request_destructive(Destructive::ToggleSession);
        assert!(!s.session);
    }

    #[test]
    fn escape_leaves_session_mode_before_it_quits() {
        let mut s = state();
        s.set_session(true);
        s.request_destructive(Destructive::Escape);
        assert!(!s.session);
        assert!(
            !s.take_commands().contains(&Command::Quit),
            "escape should exit the session, not the app"
        );

        s.request_destructive(Destructive::Escape);
        assert!(s.take_commands().contains(&Command::Quit));
    }

    #[test]
    fn sensitivity_changes_schedule_exactly_one_recompute() {
        let mut s = state();
        s.set_sensitivity(50.0);
        assert_eq!(s.take_commands(), vec![Command::Recompute]);

        // An identical value must not trigger redundant re-analysis.
        s.set_sensitivity(50.0);
        assert!(s.take_commands().is_empty());

        s.set_sensitivity(-10.0);
        assert_eq!(s.sensitivity, 0.0);
        assert_eq!(s.take_commands(), vec![Command::Recompute]);
    }

    #[test]
    fn a_slider_drag_queues_a_single_recompute() {
        let mut s = state();
        for value in [50.0, 51.0, 52.0, 53.0] {
            s.set_sensitivity(value);
        }
        assert_eq!(s.take_commands(), vec![Command::Recompute]);
        assert_eq!(s.sensitivity, 53.0);

        // Once drained, the next change queues again.
        s.set_sensitivity(60.0);
        assert_eq!(s.take_commands(), vec![Command::Recompute]);
    }

    #[test]
    fn the_distance_readout_measures_to_the_snapped_endpoint() {
        let mut s = state();
        s.set_mode(Mode::Distance);
        s.distance_anchor = Some(point(0.0, 0.0));
        s.pointer = Some(point(97.0, 0.0));
        assert!(s.measurement_text(None).contains("B(97, 0)"));

        s.snapped = Some(point(100.0, 0.0));
        let text = s.measurement_text(None);
        assert!(text.contains("B(100, 0)"), "{text}");
    }

    #[test]
    fn leaving_the_session_drops_half_placed_work() {
        let mut s = state();
        s.set_session(true);
        s.set_mode(Mode::Distance);
        s.distance_anchor = Some(point(1.0, 2.0));
        s.drag.has_selection = true;

        s.request_destructive(Destructive::ToggleSession);
        assert!(!s.session);
        assert!(s.distance_anchor.is_none());
        assert!(s.drag.rect().is_none());
    }

    #[test]
    fn leaving_the_session_clears_its_feedback() {
        let mut s = state();
        s.set_session(true);
        s.show_feedback("Session mode: measurements stay on screen");

        s.request_destructive(Destructive::ToggleSession);
        assert!(!s.session);
        assert_eq!(s.feedback_message(), None);
    }

    #[test]
    fn the_wheel_drives_whichever_control_the_mode_owns() {
        let mut s = state();

        s.set_mode(Mode::Crosshair);
        s.adjust_by_wheel(5.0);
        assert_eq!(s.sensitivity, 90.0);

        s.set_mode(Mode::RectDrag);
        s.adjust_by_wheel(-3.0);
        assert_eq!(s.snap_distance, DEFAULT_SNAP_DISTANCE - 3.0);
        assert_eq!(
            s.sensitivity, 90.0,
            "sensitivity must not move in rect mode"
        );

        s.set_mode(Mode::ColorPicker);
        s.adjust_by_wheel(4.0);
        assert_eq!(s.color_radius, 4.0);
    }

    #[test]
    fn control_values_are_clamped_to_their_slider_range() {
        let mut s = state();
        s.set_mode(Mode::ColorPicker);
        s.adjust_by_wheel(1000.0);
        assert_eq!(s.color_radius, COLOR_RADIUS_MAX);
        s.adjust_by_wheel(-1000.0);
        assert_eq!(s.color_radius, 0.0);

        s.set_mode(Mode::RectDrag);
        s.adjust_by_wheel(1000.0);
        assert_eq!(s.snap_distance, SNAP_DISTANCE_MAX);
    }

    #[test]
    fn quick_copy_emits_nothing_when_there_is_no_measurement() {
        let mut s = state();
        s.set_mode(Mode::ColorPicker);
        s.copy_and_quit(None);
        assert!(s.take_commands().is_empty());

        s.set_mode(Mode::Crosshair);
        s.copy_and_quit(Some((100.0, 50.0)));
        assert_eq!(
            s.take_commands(),
            vec![Command::CopyTextAndQuit("100 × 50 px".to_string())]
        );
    }

    #[test]
    fn copying_the_annotations_copies_them_and_quits() {
        let mut s = state();
        s.set_session(true);
        s.add_annotation(Annotation::test_rect(12.0, 34.0, 100.0, 50.0));
        s.copy_annotations();
        assert_eq!(
            s.take_commands(),
            vec![Command::CopyTextAndQuit(
                "- Rectangle @ (12, 34): 100 × 50 px".to_string()
            )]
        );
    }

    #[test]
    fn copying_no_annotations_says_so_and_stays_open() {
        let mut s = state();
        s.set_session(true);
        s.copy_annotations();
        assert!(s.take_commands().is_empty());
        assert_eq!(
            s.feedback_message().as_deref(),
            Some("No annotations to copy")
        );
    }

    #[test]
    fn export_requires_a_session_with_annotations() {
        let mut s = state();
        s.toggle_export();
        assert!(!s.export_armed, "export outside a session should be inert");

        s.set_session(true);
        s.toggle_export();
        assert!(!s.export_armed, "export needs at least one annotation");

        s.add_annotation(Annotation::test_rect(0.0, 0.0, 10.0, 10.0));
        s.toggle_export();
        assert!(s.export_armed);
    }

    #[test]
    fn exporting_without_an_annotation_says_so() {
        let mut s = state();
        s.set_session(true);
        s.toggle_export();
        assert_eq!(
            s.feedback_message().as_deref(),
            Some("Place an annotation before exporting")
        );
    }

    /// The whole screen of monitor 1, for an export that falls back to it.
    fn screen() -> Rect {
        Rect {
            monitor: 1,
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
        }
    }

    #[test]
    fn a_drag_under_a_pixel_exports_the_whole_screen() {
        let mut s = session_with_work();
        s.toggle_export();

        s.export_drag.has_selection = true;
        s.export_drag.monitor = 1;
        s.export_drag.start = (10.0, 10.0);
        s.export_drag.end = (10.2, 300.0);
        s.finish_export(screen());

        assert_eq!(s.take_commands(), vec![Command::CopyImageAndQuit(screen())]);
        assert!(!s.export_armed);
    }

    #[test]
    fn a_real_export_drag_requests_the_image() {
        let mut s = state();
        s.set_session(true);
        s.add_annotation(Annotation::test_rect(0.0, 0.0, 10.0, 10.0));
        s.toggle_export();
        let _ = s.take_commands();

        s.export_drag.has_selection = true;
        s.export_drag.monitor = 1;
        s.export_drag.start = (100.0, 80.0);
        s.export_drag.end = (20.0, 20.0);
        s.finish_export(screen());

        let commands = s.take_commands();
        let rect = commands
            .iter()
            .find_map(|c| match c {
                Command::CopyImageAndQuit(r) => Some(*r),
                _ => None,
            })
            .expect("expected an image request");
        // The drag is normalised regardless of its direction.
        assert_eq!(rect.monitor, 1);
        assert_eq!((rect.x, rect.y), (20.0, 20.0));
        assert_eq!((rect.width, rect.height), (80.0, 60.0));
    }

    #[test]
    fn toggling_the_export_arms_it_then_disarms_it() {
        let mut s = session_with_work();
        s.toggle_export();
        assert!(s.export_armed);

        s.toggle_export();
        assert!(!s.export_armed);
    }

    #[test]
    fn arming_the_export_drops_a_half_placed_distance() {
        // The armed export hides the anchor, so the next Z would clear it
        // instead of undoing an annotation.
        let mut s = session_with_work();
        s.set_mode(Mode::Distance);
        s.distance_anchor = Some(point(1.0, 2.0));

        s.toggle_export();
        assert!(s.export_armed);
        assert!(s.distance_anchor.is_none());
    }

    #[test]
    fn toggling_the_export_ends_a_held_discard() {
        let mut s = session_with_work();
        let t0 = Instant::now();
        s.request_destructive_at(Destructive::ToggleSession, t0);

        s.toggle_export();
        assert_eq!(s.destructive_prompt(), None);
        frames(&mut s, t0, 1100);
        assert!(s.session, "the held discard must not confirm");
    }

    #[test]
    fn exporting_a_region_requests_the_image_and_disarms() {
        let mut s = session_with_work();
        s.toggle_export();

        s.export_region(screen());
        assert_eq!(s.take_commands(), vec![Command::CopyImageAndQuit(screen())]);
        assert!(!s.export_armed);
    }

    #[test]
    fn undoing_the_last_annotation_disarms_the_export() {
        let mut s = session_with_work();
        s.toggle_export();

        assert!(s.undo());
        assert!(!s.export_armed);
    }

    #[test]
    fn an_undo_that_leaves_an_annotation_keeps_the_export_armed() {
        let mut s = session_with_work();
        s.add_annotation(Annotation::test_rect(5.0, 5.0, 20.0, 20.0));
        s.toggle_export();

        assert!(s.undo());
        assert!(s.export_armed);
    }

    #[test]
    fn switching_mode_cancels_the_export() {
        let mut s = session_with_work();
        s.toggle_export();

        s.set_mode(Mode::Distance);
        assert!(!s.export_armed);
    }

    #[test]
    fn leaving_the_session_cancels_the_export() {
        let mut s = session_with_work();
        s.toggle_export();

        s.set_session(false);
        assert!(!s.export_armed);
    }

    #[test]
    fn a_drag_is_judged_by_the_cursor_not_the_snapped_corners() {
        // Regression: with snapping on, a real drag whose ends both land on the
        // same edge pixel has `start == end`. Judging it from those corners
        // reported "no movement" and silently discarded the selection, so short
        // drags started next to a UI edge did nothing at all.
        let drag = DragState {
            active: true,
            has_selection: false,
            monitor: 0,
            press: (100.0, 100.0),
            // Both corners snapped onto the same edge pixel.
            start: (96.0, 96.0),
            end: (96.0, 96.0),
            ..DragState::default()
        };

        assert!(
            drag.is_drag((100.0, 112.0), 2.0),
            "a 12 px drag is a drag however its corners snapped",
        );
        assert!(
            !drag.is_drag((101.0, 101.0), 2.0),
            "a 1 px wobble is a click"
        );
        // Exactly at the threshold counts, so the boundary is not a dead zone.
        assert!(drag.is_drag((102.0, 100.0), 2.0));
    }

    #[test]
    fn drag_rects_normalise_in_every_direction() {
        let mut drag = DragState {
            active: false,
            has_selection: true,
            monitor: 0,
            start: (100.0, 100.0),
            end: (40.0, 30.0),
            press: (100.0, 100.0),
            ..DragState::default()
        };
        let rect = drag.rect().expect("selection");
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (40.0, 30.0, 60.0, 70.0)
        );

        drag.clear();
        assert!(drag.rect().is_none());
    }

    // ---- guides --------------------------------------------------------

    /// A session placing a guide, with the pointer at (100, 50) on monitor 0.
    fn placing_guide() -> RulerState {
        let mut s = state();
        s.set_session(true);
        s.pointer = Some(point(100.0, 50.0));
        s.start_or_turn_guide();
        s
    }

    fn guide_at(monitor: usize, x: f32, y: f32, orientation: Orientation) -> Annotation {
        Annotation {
            at: Point { monitor, x, y },
            kind: AnnotationKind::Guide { orientation },
        }
    }

    #[test]
    fn g_starts_placing_a_vertical_guide() {
        let s = placing_guide();
        let guide = s.guide.expect("placing a guide");
        assert_eq!(guide.orientation, Orientation::Vertical);
    }

    #[test]
    fn placing_a_guide_keeps_the_mode() {
        let mut s = state();
        s.set_session(true);
        s.set_mode(Mode::RectDrag);
        s.start_or_turn_guide();
        assert_eq!(s.mode, Mode::RectDrag);
    }

    #[test]
    fn while_a_guide_is_placed_the_wheel_drives_the_snap_distance_in_every_mode() {
        for mode in Mode::ALL {
            let mut s = state();
            s.set_session(true);
            s.set_mode(mode);
            s.start_or_turn_guide();
            let (sensitivity, radius) = (s.sensitivity, s.color_radius);

            s.adjust_by_wheel(3.0);
            assert_eq!(s.snap_distance, DEFAULT_SNAP_DISTANCE + 3.0, "{mode:?}");
            assert_eq!(s.sensitivity, sensitivity, "{mode:?}");
            assert_eq!(s.color_radius, radius, "{mode:?}");
        }
    }

    #[test]
    fn while_a_guide_is_placed_the_panel_shows_the_guide_dials() {
        let mut s = state();
        s.set_session(true);
        s.set_mode(Mode::ColorPicker);
        s.start_or_turn_guide();
        assert_eq!(s.controls(), GUIDE_CONTROLS);
    }

    #[test]
    fn cancelling_the_guide_brings_back_the_mode_dials() {
        let mut s = placing_guide();
        s.cancel_guide();
        assert_eq!(s.controls(), Mode::Crosshair.controls());
    }

    #[test]
    fn placing_the_guide_brings_back_the_mode_dials() {
        let mut s = placing_guide();
        s.place_guide(0);
        assert_eq!(s.controls(), Mode::Crosshair.controls());
    }

    #[test]
    fn g_again_turns_the_guide_between_vertical_and_horizontal() {
        let mut s = placing_guide();
        s.start_or_turn_guide();
        assert_eq!(s.guide.unwrap().orientation, Orientation::Horizontal);
        s.start_or_turn_guide();
        assert_eq!(s.guide.unwrap().orientation, Orientation::Vertical);
    }

    #[test]
    fn g_in_quick_mode_turns_session_mode_on() {
        let mut s = state();
        s.start_or_turn_guide();
        assert!(s.session);
        assert!(s.guide.is_some());
        assert_eq!(
            s.feedback_message().as_deref(),
            Some("Session mode: measurements stay on screen")
        );
    }

    #[test]
    fn starting_a_guide_drops_a_half_placed_distance() {
        let mut s = state();
        s.set_session(true);
        s.set_mode(Mode::Distance);
        s.distance_anchor = Some(point(1.0, 2.0));
        s.start_or_turn_guide();
        assert_eq!(s.distance_anchor, None);
    }

    #[test]
    fn starting_a_guide_disarms_the_export() {
        let mut s = session_with_work();
        s.toggle_export();
        s.start_or_turn_guide();
        assert!(!s.export_armed);
        assert!(s.guide.is_some());
    }

    #[test]
    fn switching_mode_cancels_the_guide_placement() {
        let mut s = placing_guide();
        s.set_mode(Mode::Distance);
        assert_eq!(s.guide, None);
    }

    #[test]
    fn leaving_the_session_cancels_the_guide_placement() {
        let mut s = placing_guide();
        s.set_session(false);
        assert_eq!(s.guide, None);
    }

    #[test]
    fn arming_the_export_cancels_the_guide_placement() {
        let mut s = placing_guide();
        s.add_annotation(Annotation::test_rect(0.0, 0.0, 10.0, 10.0));
        s.toggle_export();
        assert!(s.export_armed);
        assert_eq!(s.guide, None);
    }

    #[test]
    fn a_click_places_the_guide_where_its_preview_is() {
        let mut s = placing_guide();
        s.place_guide(0);
        assert_eq!(s.guide, None, "one guide per G");
        assert_eq!(
            s.annotations,
            vec![guide_at(0, 100.0, 50.0, Orientation::Vertical)]
        );
    }

    #[test]
    fn a_click_on_another_monitor_than_the_preview_places_nothing() {
        let mut s = placing_guide();
        s.place_guide(1);
        assert!(s.annotations.is_empty());
        assert!(s.guide.is_some(), "still placing");
    }

    #[test]
    fn a_guide_with_no_edge_in_range_follows_the_cursor() {
        let mut s = placing_guide();
        let guide = s.guide.as_mut().unwrap();
        guide.follow(point(30.5, 40.5), None);
        assert_eq!(guide.at, Some(point(30.5, 40.5)));
        assert!(!guide.snapped);
    }

    #[test]
    fn a_snapped_guide_moves_only_across_itself() {
        let mut vertical = GuidePlacement {
            orientation: Orientation::Vertical,
            at: None,
            snapped: false,
        };
        vertical.follow(point(30.5, 40.5), Some(33.0));
        assert_eq!(vertical.at, Some(point(33.0, 40.5)));
        assert!(vertical.snapped);

        let mut horizontal = GuidePlacement {
            orientation: Orientation::Horizontal,
            ..vertical
        };
        horizontal.follow(point(30.5, 40.5), Some(42.0));
        assert_eq!(horizontal.at, Some(point(30.5, 42.0)));
    }

    #[test]
    fn undo_removes_a_placed_guide() {
        let mut s = placing_guide();
        s.place_guide(0);
        assert!(s.undo());
        assert!(s.annotations.is_empty());
    }

    #[test]
    fn redo_puts_an_undone_guide_back() {
        let mut s = placing_guide();
        s.place_guide(0);
        s.undo();
        assert!(s.redo());
        assert_eq!(
            s.annotations,
            vec![guide_at(0, 100.0, 50.0, Orientation::Vertical)]
        );
    }

    #[test]
    fn a_placed_guide_is_work_to_lose() {
        let mut s = placing_guide();
        s.place_guide(0);
        s.request_destructive(Destructive::ToggleSession);
        assert!(s.session, "leaving has to be held");
        assert!(s.holding());
    }

    #[test]
    fn guide_positions_print_to_at_most_one_decimal() {
        assert_eq!(format_guide(Orientation::Vertical, 412.0), "x = 412");
        assert_eq!(format_guide(Orientation::Horizontal, 230.5), "y = 230.5");
        assert_eq!(format_guide(Orientation::Vertical, 412.04), "x = 412");
    }

    #[test]
    fn markdown_export_lists_a_guide_by_its_position() {
        let mut s = state();
        s.add_annotation(guide_at(0, 412.0, 80.0, Orientation::Vertical));
        s.add_annotation(guide_at(0, 12.0, 230.5, Orientation::Horizontal));
        assert_eq!(
            s.annotations_markdown(),
            "- Vertical guide at x = 412 px\n- Horizontal guide at y = 230.5 px"
        );
    }

    #[test]
    fn markdown_export_names_the_monitor_of_a_guide_when_annotations_span_several() {
        let mut s = state();
        s.add_annotation(Annotation::test_rect(12.0, 34.0, 100.0, 50.0));
        s.add_annotation(guide_at(1, 412.0, 80.0, Orientation::Vertical));
        let markdown = s.annotations_markdown();
        let lines: Vec<&str> = markdown.lines().collect();
        assert_eq!(lines[1], "- Vertical guide at x = 412 px on monitor 2");
    }

    // ---- measuring to guides ------------------------------------------

    #[test]
    fn shift_measures_to_guides_only_in_a_session() {
        let mut s = state();
        s.set_session(true);
        assert!(s.hold_guides_only());
        assert_eq!(s.measured_to(), MeasuredTo::GuidesOnly);
    }

    #[test]
    fn shift_does_nothing_outside_a_session() {
        let mut s = state();
        assert!(!s.hold_guides_only());
        assert_eq!(s.measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn releasing_shift_measures_to_edges_and_guides_again() {
        let mut s = state();
        s.set_session(true);
        s.hold_guides_only();
        assert!(s.release_guides_only());
        assert_eq!(s.measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn losing_the_focus_ends_guides_only() {
        let mut s = state();
        s.set_session(true);
        s.hold_guides_only();
        s.focus_lost();
        assert_eq!(s.measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn leaving_the_session_ends_guides_only() {
        let mut s = state();
        s.set_session(true);
        s.hold_guides_only();
        s.set_session(false);
        s.set_session(true);
        assert_eq!(s.measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn guides_only_applies_to_the_crosshair_and_the_snapping_modes_alone() {
        let mut s = state();
        s.set_session(true);
        s.hold_guides_only();
        for mode in Mode::ALL {
            s.set_mode(mode);
            let expected = if matches!(mode, Mode::Crosshair | Mode::RectDrag | Mode::Distance) {
                MeasuredTo::GuidesOnly
            } else {
                MeasuredTo::EdgesAndGuides
            };
            assert_eq!(s.measured_to(), expected, "{mode:?}");
        }
    }

    #[test]
    fn markdown_export_marks_a_crosshair_measured_to_guides_only() {
        let mut s = state();
        s.add_annotation(Annotation {
            at: point(60.0, 30.0),
            kind: AnnotationKind::Crosshair {
                north: 6.0,
                south: 54.0,
                west: 40.0,
                east: 412.0,
                measured_to: MeasuredTo::GuidesOnly,
            },
        });
        assert_eq!(
            s.annotations_markdown(),
            "- Crosshair @ (60, 30): 372 \u{00D7} 48 px (guides only)"
        );
    }

    #[test]
    fn markdown_export_marks_a_rectangle_snapped_to_guides_only() {
        let mut s = state();
        s.add_annotation(Annotation {
            at: point(40.0, 6.0),
            kind: AnnotationKind::Rect {
                width: 372.0,
                height: 48.0,
                mode: Mode::RectDrag,
                measured_to: MeasuredTo::GuidesOnly,
            },
        });
        assert_eq!(
            s.annotations_markdown(),
            "- Rectangle @ (40, 6): 372 \u{00D7} 48 px (guides only)"
        );
    }

    #[test]
    fn markdown_export_marks_a_distance_snapped_to_guides_only() {
        let mut s = state();
        s.add_annotation(Annotation {
            at: point(40.0, 6.0),
            kind: AnnotationKind::Distance {
                to_x: 412.0,
                to_y: 6.0,
                measured_to: MeasuredTo::GuidesOnly,
            },
        });
        assert_eq!(
            s.annotations_markdown(),
            "- Distance: A(40, 6) \u{2192} B(412, 6) \u{2014} 372 px (guides only)"
        );
    }

    #[test]
    fn two_parallel_guides_make_one_pair() {
        let mut s = state();
        s.add_annotation(guide_at(0, 412.0, 0.0, Orientation::Vertical));
        s.add_annotation(guide_at(0, 40.0, 0.0, Orientation::Vertical));
        assert_eq!(
            s.guide_pairs(),
            vec![GuidePair {
                monitor: 0,
                orientation: Orientation::Vertical,
                from: 40.0,
                to: 412.0,
            }]
        );
    }

    #[test]
    fn three_parallel_guides_make_two_pairs_of_neighbours() {
        let mut s = state();
        for y in [148.0, 52.0, 100.0] {
            s.add_annotation(guide_at(0, 0.0, y, Orientation::Horizontal));
        }
        let pairs: Vec<(f32, f32)> = s.guide_pairs().iter().map(|p| (p.from, p.to)).collect();
        assert_eq!(pairs, vec![(52.0, 100.0), (100.0, 148.0)]);
    }

    #[test]
    fn guides_of_different_orientations_do_not_pair() {
        let mut s = state();
        s.add_annotation(guide_at(0, 40.0, 80.0, Orientation::Vertical));
        s.add_annotation(guide_at(0, 60.0, 100.0, Orientation::Horizontal));
        assert_eq!(s.guide_pairs(), vec![]);
    }

    #[test]
    fn guides_on_different_monitors_do_not_pair() {
        let mut s = state();
        s.add_annotation(guide_at(0, 40.0, 0.0, Orientation::Vertical));
        s.add_annotation(guide_at(1, 412.0, 0.0, Orientation::Vertical));
        assert_eq!(s.guide_pairs(), vec![]);
    }

    #[test]
    fn guides_at_the_same_position_make_no_pair_of_their_own() {
        let mut s = state();
        s.add_annotation(guide_at(0, 40.0, 0.0, Orientation::Vertical));
        s.add_annotation(guide_at(0, 40.0, 90.0, Orientation::Vertical));
        s.add_annotation(guide_at(0, 412.0, 0.0, Orientation::Vertical));
        let pairs: Vec<(f32, f32)> = s.guide_pairs().iter().map(|p| (p.from, p.to)).collect();
        assert_eq!(pairs, vec![(40.0, 412.0)]);
    }

    #[test]
    fn markdown_export_lists_the_distance_between_neighbouring_guides_after_the_annotations() {
        let mut s = state();
        s.add_annotation(guide_at(0, 412.0, 0.0, Orientation::Vertical));
        s.add_annotation(guide_at(0, 40.0, 0.0, Orientation::Vertical));
        assert_eq!(
            s.annotations_markdown(),
            "- Vertical guide at x = 412 px\n\
             - Vertical guide at x = 40 px\n\
             - 372 px between vertical guides at x = 40 and x = 412"
        );
    }

    #[test]
    fn markdown_export_names_the_monitor_of_a_guide_pair_when_annotations_span_several() {
        let mut s = state();
        s.add_annotation(Annotation::test_rect(12.0, 34.0, 100.0, 50.0));
        s.add_annotation(guide_at(1, 52.0, 0.0, Orientation::Horizontal));
        s.add_annotation(guide_at(1, 52.0, 100.5, Orientation::Horizontal));
        s.add_annotation(guide_at(1, 52.0, 52.0, Orientation::Horizontal));
        let markdown = s.annotations_markdown();
        let pairs: Vec<&str> = markdown.lines().skip(4).collect();
        assert_eq!(
            pairs,
            vec![
                "- 52 px between horizontal guides at y = 0 and y = 52 on monitor 2",
                "- 48.5 px between horizontal guides at y = 52 and y = 100.5 on monitor 2",
            ]
        );
    }

    /// A session in `mode`, with Shift held when `held`.
    fn session_in(mode: Mode, held: bool) -> RulerState {
        let mut s = state();
        s.set_session(true);
        s.set_mode(mode);
        if held {
            s.hold_guides_only();
        }
        s
    }

    #[test]
    fn a_distance_with_both_points_placed_with_shift_is_guides_only() {
        let mut s = session_in(Mode::Distance, true);
        s.set_distance_anchor(Some(point(40.0, 6.0)));
        assert_eq!(s.distance_measured_to(), MeasuredTo::GuidesOnly);
    }

    #[test]
    fn a_distance_whose_point_a_was_placed_without_shift_is_not_guides_only() {
        let mut s = session_in(Mode::Distance, false);
        s.set_distance_anchor(Some(point(40.0, 6.0)));
        s.hold_guides_only();
        assert_eq!(s.distance_measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn a_distance_whose_point_b_is_placed_without_shift_is_not_guides_only() {
        let mut s = session_in(Mode::Distance, true);
        s.set_distance_anchor(Some(point(40.0, 6.0)));
        s.release_guides_only();
        assert_eq!(s.distance_measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn a_rectangle_pressed_and_released_with_shift_is_guides_only() {
        let mut s = session_in(Mode::RectDrag, true);
        s.start_drag(0, (40.0, 6.0), (40.0, 6.0));
        assert_eq!(s.rect_measured_to(), MeasuredTo::GuidesOnly);
    }

    #[test]
    fn a_rectangle_pressed_without_shift_is_not_guides_only() {
        let mut s = session_in(Mode::RectDrag, false);
        s.start_drag(0, (40.0, 6.0), (40.0, 6.0));
        s.hold_guides_only();
        assert_eq!(s.rect_measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn a_rectangle_released_without_shift_is_not_guides_only() {
        let mut s = session_in(Mode::RectDrag, true);
        s.start_drag(0, (40.0, 6.0), (40.0, 6.0));
        s.release_guides_only();
        assert_eq!(s.rect_measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn a_container_is_never_guides_only() {
        let mut s = session_in(Mode::RectDrag, true);
        s.start_drag(0, (40.0, 6.0), (40.0, 6.0));
        s.set_mode(Mode::Container);
        assert_eq!(s.rect_measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn an_active_drag_follows_the_placement() {
        let mut drag = DragState::pressed(0, (1.0, 2.0), (1.0, 2.0));
        drag.follow(Some(point(30.0, 40.0)));
        assert_eq!(drag.end, (30.0, 40.0));
    }

    #[test]
    fn a_drag_does_not_follow_a_placement_on_another_monitor() {
        let mut drag = DragState::pressed(1, (1.0, 2.0), (1.0, 2.0));
        drag.follow(Some(point(30.0, 40.0)));
        assert_eq!(drag.end, (1.0, 2.0));
    }

    #[test]
    fn a_finished_drag_does_not_follow_the_placement() {
        let mut drag = DragState::pressed(0, (1.0, 2.0), (1.0, 2.0));
        drag.active = false;
        drag.follow(Some(point(30.0, 40.0)));
        assert_eq!(drag.end, (1.0, 2.0));
    }

    // ---- removing annotations and the edit history ----------------------

    /// A session with three rectangles, at x = 0, 100 and 200, in that order.
    fn session_with_three() -> RulerState {
        let mut s = state();
        s.set_session(true);
        for x in [0.0, 100.0, 200.0] {
            s.add_annotation(Annotation::test_rect(x, 0.0, 50.0, 50.0));
        }
        s
    }

    /// The x of each annotation, in list order.
    fn xs(s: &RulerState) -> Vec<f32> {
        s.annotations.iter().map(|a| a.at.x).collect()
    }

    #[test]
    fn removing_an_annotation_takes_it_out_of_the_list() {
        let mut s = session_with_three();
        let removed = s.remove_annotation(1).expect("an annotation at 1");
        assert_eq!(removed.at.x, 100.0);
        assert_eq!(xs(&s), vec![0.0, 200.0]);
    }

    #[test]
    fn removing_past_the_end_changes_nothing() {
        let mut s = session_with_three();
        assert_eq!(s.remove_annotation(3), None);
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0]);
        assert!(s.undo(), "the last placement is still the one undone");
        assert_eq!(xs(&s), vec![0.0, 100.0]);
    }

    #[test]
    fn undoing_a_removal_puts_the_annotation_back_at_its_place() {
        let mut s = session_with_three();
        s.remove_annotation(1);
        assert!(s.undo());
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0]);
    }

    #[test]
    fn redoing_a_removal_removes_the_annotation_again() {
        let mut s = session_with_three();
        s.remove_annotation(1);
        s.undo();
        assert!(s.redo());
        assert_eq!(xs(&s), vec![0.0, 200.0]);
    }

    #[test]
    fn placing_an_annotation_after_an_undone_removal_discards_the_redo() {
        let mut s = session_with_three();
        s.remove_annotation(1);
        s.undo();
        s.add_annotation(Annotation::test_rect(300.0, 0.0, 50.0, 50.0));
        assert!(!s.redo());
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0, 300.0]);
    }

    #[test]
    fn a_removal_discards_the_redo() {
        let mut s = session_with_three();
        s.undo();
        s.remove_annotation(0);
        assert!(!s.redo(), "the undone placement is gone for good");
        assert_eq!(xs(&s), vec![100.0]);
    }

    #[test]
    fn undo_takes_back_placements_and_removals_in_reverse_order() {
        let mut s = session_with_three();
        s.remove_annotation(0);
        s.add_annotation(Annotation::test_rect(300.0, 0.0, 50.0, 50.0));
        s.remove_annotation(1);
        assert_eq!(xs(&s), vec![100.0, 300.0]);

        assert!(s.undo());
        assert_eq!(xs(&s), vec![100.0, 200.0, 300.0]);
        assert!(s.undo());
        assert_eq!(xs(&s), vec![100.0, 200.0]);
        assert!(s.undo());
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0]);
        assert!(s.undo());
        assert_eq!(xs(&s), vec![0.0, 100.0]);

        // And redo walks them forward again.
        for _ in 0..4 {
            assert!(s.redo());
        }
        assert_eq!(xs(&s), vec![100.0, 300.0]);
        assert!(!s.redo());
    }

    #[test]
    fn removing_an_annotation_ends_a_hold() {
        let mut s = session_with_work();
        s.request_destructive(Destructive::ToggleSession);
        s.remove_annotation(0);
        assert_eq!(s.destructive_prompt(), None);
        assert!(s.session);
    }

    #[test]
    fn removing_the_last_annotation_disarms_the_export() {
        let mut s = session_with_work();
        s.toggle_export();
        assert!(s.export_armed);
        s.remove_annotation(0);
        assert!(!s.export_armed);
    }

    #[test]
    fn redoing_the_removal_of_the_last_annotation_disarms_the_export() {
        let mut s = session_with_work();
        s.remove_annotation(0);
        s.undo();
        s.toggle_export();
        assert!(s.export_armed);
        assert!(s.redo());
        assert!(!s.export_armed);
    }

    #[test]
    fn leaving_the_session_forgets_the_edit_history() {
        let mut s = session_with_three();
        s.remove_annotation(1);
        s.set_session(false);
        s.set_session(true);
        assert!(!s.undo());
        assert!(s.annotations.is_empty());
    }

    #[test]
    fn a_right_click_on_an_annotation_removes_it_and_says_so() {
        let mut s = session_with_three();
        // On the left side of the rectangle at x = 100.
        assert!(s.remove_at(point(101.0, 25.0)));
        assert_eq!(xs(&s), vec![0.0, 200.0]);
        assert_eq!(
            s.feedback_message().as_deref(),
            Some("Rectangle removed — Ctrl+Z to restore")
        );
    }

    #[test]
    fn a_right_click_names_a_removed_guide_by_its_orientation() {
        let mut s = state();
        s.set_session(true);
        s.add_annotation(guide_at(0, 400.0, 80.0, Orientation::Horizontal));
        assert!(s.remove_at(point(10.0, 82.0)));
        assert_eq!(
            s.feedback_message().as_deref(),
            Some("Horizontal guide removed — Ctrl+Z to restore")
        );
    }

    #[test]
    fn a_right_click_on_nothing_removes_nothing() {
        let mut s = session_with_three();
        // Inside the rectangle at x = 100, away from its outline.
        assert!(!s.remove_at(point(125.0, 25.0)));
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0]);
        assert_eq!(s.feedback_message(), None);
    }

    #[test]
    fn a_right_click_is_ignored_in_quick_mode() {
        let mut s = state();
        s.add_annotation(Annotation::test_rect(0.0, 0.0, 50.0, 50.0));
        assert!(!s.remove_at(point(0.0, 25.0)));
        assert_eq!(s.annotations.len(), 1);
    }

    #[test]
    fn a_right_click_is_ignored_while_a_guide_is_placed() {
        let mut s = session_with_three();
        s.start_or_turn_guide();
        assert!(!s.remove_at(point(101.0, 25.0)));
        assert_eq!(s.annotations.len(), 3);
    }

    #[test]
    fn a_right_click_is_ignored_while_the_export_is_armed() {
        let mut s = session_with_three();
        s.toggle_export();
        assert!(!s.remove_at(point(101.0, 25.0)));
        assert_eq!(s.annotations.len(), 3);
        assert!(s.export_armed);
    }

    #[test]
    fn a_right_click_is_ignored_while_a_distance_is_half_placed() {
        let mut s = session_with_three();
        s.set_mode(Mode::Distance);
        s.set_distance_anchor(Some(point(400.0, 400.0)));
        assert!(!s.remove_at(point(101.0, 25.0)));
        assert_eq!(s.annotations.len(), 3);
    }

    #[test]
    fn the_edit_mode_is_off_while_a_distance_is_half_placed() {
        let mut s = session_with_work();
        s.set_mode(Mode::Distance);
        s.press_edit_key();
        s.set_distance_anchor(Some(point(400.0, 400.0)));
        assert!(!s.editing());
        s.set_distance_anchor(None);
        assert!(s.editing());
    }

    #[test]
    fn holding_ctrl_in_a_session_turns_the_edit_mode_on() {
        let mut s = session_with_work();
        assert!(!s.editing());
        assert!(s.press_edit_key());
        assert!(s.editing());
        assert!(!s.press_edit_key(), "a repeat changes nothing");
    }

    #[test]
    fn releasing_ctrl_ends_the_edit_mode() {
        let mut s = session_with_work();
        s.press_edit_key();
        assert!(s.release_edit_key());
        assert!(!s.editing());
    }

    #[test]
    fn losing_the_focus_ends_the_edit_mode() {
        let mut s = session_with_work();
        s.press_edit_key();
        s.focus_lost();
        assert!(!s.editing());
    }

    #[test]
    fn ctrl_held_in_quick_mode_edits_once_the_session_starts() {
        let mut s = state();
        s.press_edit_key();
        assert!(!s.editing(), "quick mode has nothing to edit");
        s.set_session(true);
        assert!(s.editing());
    }

    #[test]
    fn the_edit_mode_is_off_while_a_guide_is_placed() {
        let mut s = session_with_work();
        s.press_edit_key();
        s.start_or_turn_guide();
        assert!(!s.editing());
        s.cancel_guide();
        assert!(s.editing());
    }

    #[test]
    fn the_edit_mode_is_off_while_the_export_is_armed() {
        let mut s = session_with_work();
        s.press_edit_key();
        s.toggle_export();
        assert!(!s.editing());
        s.toggle_export();
        assert!(s.editing());
    }

    // ---- moving annotations ---------------------------------------------

    /// [`session_with_three`] in the edit mode: Ctrl held.
    fn editing_three() -> RulerState {
        let mut s = session_with_three();
        s.press_edit_key();
        s
    }

    /// The rectangle at x = 100 with its left side moved to x = `left`.
    fn left_side_at(left: f32) -> Annotation {
        Annotation::test_rect(left, 0.0, 150.0 - left, 50.0)
    }

    /// Moves the left side of the rectangle at x = 100 to x = 90 and
    /// releases.
    fn move_left_side(s: &mut RulerState) {
        assert!(s.start_move(point(101.0, 25.0)));
        s.move_to(left_side_at(90.0), Grip::Side(hit::Side::Left));
        assert!(s.finish_move());
    }

    #[test]
    fn a_press_on_a_grip_in_the_edit_mode_starts_a_move_of_that_part() {
        let mut s = editing_three();
        assert!(s.start_move(point(101.0, 25.0)));
        let moving = s.moving().expect("a move");
        assert_eq!(moving.index, 1);
        assert_eq!(moving.grip, Grip::Side(hit::Side::Left));
        assert!(!moving.travelled);
    }

    #[test]
    fn a_press_on_nothing_starts_no_move() {
        let mut s = editing_three();
        assert!(!s.start_move(point(125.0, 25.0)));
        assert!(s.moving().is_none());
    }

    #[test]
    fn a_press_on_a_distance_connector_starts_no_move() {
        let mut s = state();
        s.set_session(true);
        s.add_annotation(Annotation {
            at: point(100.0, 100.0),
            kind: AnnotationKind::Distance {
                to_x: 300.0,
                to_y: 100.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        });
        assert!(!s.start_move(point(200.0, 102.0)));
        assert!(s.start_move(point(300.0, 102.0)), "on its end B");
    }

    #[test]
    fn a_move_cannot_start_in_quick_mode() {
        let mut s = state();
        s.add_annotation(Annotation::test_rect(0.0, 0.0, 50.0, 50.0));
        assert!(!s.start_move(point(0.0, 25.0)));
    }

    #[test]
    fn a_move_draws_the_annotation_where_it_goes_at_its_own_index() {
        let mut s = editing_three();
        s.start_move(point(101.0, 25.0));
        s.move_to(left_side_at(90.0), Grip::Side(hit::Side::Left));
        assert_eq!(xs(&s), vec![0.0, 90.0, 200.0]);
        assert!(s.moving().expect("still moving").travelled);
    }

    #[test]
    fn a_move_onto_another_monitor_is_ignored() {
        let mut s = editing_three();
        s.start_move(point(101.0, 25.0));
        let mut elsewhere = left_side_at(90.0);
        elsewhere.at.monitor = 1;
        s.move_to(elsewhere, Grip::Side(hit::Side::Left));
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0]);
        assert_eq!(s.annotations[1].at.monitor, 0);
    }

    #[test]
    fn a_finished_move_is_one_edit_that_undo_takes_back() {
        let mut s = editing_three();
        move_left_side(&mut s);
        assert!(s.moving().is_none());
        assert!(s.undo());
        assert_eq!(
            s.annotations[1],
            Annotation::test_rect(100.0, 0.0, 50.0, 50.0)
        );
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0], "the placements stay");
    }

    #[test]
    fn redoing_a_move_moves_the_annotation_again() {
        let mut s = editing_three();
        move_left_side(&mut s);
        s.undo();
        assert!(s.redo());
        assert_eq!(s.annotations[1], left_side_at(90.0));
    }

    #[test]
    fn a_new_edit_after_an_undone_move_discards_the_redo() {
        let mut s = editing_three();
        move_left_side(&mut s);
        s.undo();
        s.add_annotation(Annotation::test_rect(300.0, 0.0, 50.0, 50.0));
        assert!(!s.redo());
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0, 300.0]);
    }

    #[test]
    fn a_move_discards_the_redo() {
        let mut s = editing_three();
        s.undo();
        move_left_side(&mut s);
        assert!(!s.redo(), "the undone placement is gone for good");
    }

    #[test]
    fn a_press_and_release_without_travel_records_no_edit() {
        let mut s = editing_three();
        assert!(s.start_move(point(101.0, 25.0)));
        assert!(!s.finish_move());
        assert!(s.moving().is_none());
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0]);
        // The last edit is still the third placement.
        assert!(s.undo());
        assert_eq!(xs(&s), vec![0.0, 100.0]);
    }

    #[test]
    fn a_move_released_where_it_started_records_no_edit() {
        let mut s = editing_three();
        s.start_move(point(101.0, 25.0));
        s.move_to(left_side_at(90.0), Grip::Side(hit::Side::Left));
        s.move_to(left_side_at(100.0), Grip::Side(hit::Side::Left));
        assert!(!s.finish_move());
        assert!(s.undo());
        assert_eq!(xs(&s), vec![0.0, 100.0]);
    }

    #[test]
    fn a_cancelled_move_puts_the_annotation_back_and_records_nothing() {
        let mut s = editing_three();
        s.start_move(point(101.0, 25.0));
        s.move_to(left_side_at(90.0), Grip::Side(hit::Side::Left));
        assert!(s.cancel_move());
        assert!(s.moving().is_none());
        assert_eq!(
            s.annotations[1],
            Annotation::test_rect(100.0, 0.0, 50.0, 50.0)
        );
        assert!(s.undo());
        assert_eq!(xs(&s), vec![0.0, 100.0]);
    }

    #[test]
    fn cancelling_with_no_move_in_progress_changes_nothing() {
        let mut s = editing_three();
        assert!(!s.cancel_move());
        assert_eq!(xs(&s), vec![0.0, 100.0, 200.0]);
    }

    #[test]
    fn a_right_click_during_a_move_is_ignored() {
        let mut s = editing_three();
        s.start_move(point(101.0, 25.0));
        assert!(!s.remove_at(point(201.0, 25.0)));
        assert_eq!(s.annotations.len(), 3);
        assert!(s.moving().is_some());
    }

    #[test]
    fn no_second_move_starts_during_a_move() {
        let mut s = editing_three();
        s.start_move(point(101.0, 25.0));
        assert!(!s.start_move(point(201.0, 25.0)));
        assert_eq!(s.moving().map(|m| m.index), Some(1));
    }

    #[test]
    fn the_edit_mode_is_off_during_a_move() {
        let mut s = editing_three();
        s.start_move(point(101.0, 25.0));
        assert!(!s.editing());
        s.cancel_move();
        assert!(s.editing());
    }

    #[test]
    fn undo_during_a_move_puts_the_annotation_back_before_undoing() {
        let mut s = editing_three();
        s.start_move(point(101.0, 25.0));
        s.move_to(left_side_at(90.0), Grip::Side(hit::Side::Left));
        assert!(s.undo());
        assert!(s.moving().is_none());
        assert_eq!(
            s.annotations,
            vec![
                Annotation::test_rect(0.0, 0.0, 50.0, 50.0),
                Annotation::test_rect(100.0, 0.0, 50.0, 50.0),
            ]
        );
    }

    #[test]
    fn leaving_the_session_ends_a_move() {
        let mut s = editing_three();
        s.start_move(point(101.0, 25.0));
        s.set_session(false);
        assert!(s.moving().is_none());
        assert!(!s.finish_move());
    }

    #[test]
    fn a_move_measures_to_guides_only_while_shift_is_held_in_any_mode() {
        let mut s = session_with_three();
        s.set_mode(Mode::ColorPicker);
        s.hold_guides_only();
        assert_eq!(s.measured_to(), MeasuredTo::EdgesAndGuides);
        assert_eq!(s.move_measured_to(), MeasuredTo::GuidesOnly);
        s.release_guides_only();
        assert_eq!(s.move_measured_to(), MeasuredTo::EdgesAndGuides);
    }

    #[test]
    fn a_line_rectangle_is_placeable() {
        let line = Rect {
            monitor: 0,
            x: 10.0,
            y: 10.0,
            width: 200.0,
            height: 0.0,
        };
        assert!(placeable(&line));
    }

    #[test]
    fn a_point_rectangle_is_not_placeable() {
        let point = Rect {
            monitor: 0,
            x: 10.0,
            y: 10.0,
            width: 0.5,
            height: 0.5,
        };
        assert!(!placeable(&point));
    }

    #[test]
    fn a_corner_dropped_on_the_opposite_corner_records_no_edit() {
        let mut s = editing_three();
        // The top-left corner of the rectangle at x = 100, dropped on its
        // bottom-right corner at (150, 50).
        assert!(s.start_move(point(101.0, 1.0)));
        s.move_to(
            Annotation::test_rect(150.0, 50.0, 0.0, 0.0),
            Grip::Corner(hit::Corner::BottomRight),
        );
        assert!(!s.finish_move());
        assert_eq!(
            s.annotations[1],
            Annotation::test_rect(100.0, 0.0, 50.0, 50.0)
        );
        assert_eq!(
            s.feedback_message().as_deref(),
            Some("Rectangle too small — put back")
        );
        assert!(s.undo());
        assert_eq!(xs(&s), vec![0.0, 100.0], "the last edit is a placement");
    }

    #[test]
    fn a_rectangle_moved_into_a_line_is_kept() {
        let mut s = editing_three();
        assert!(s.start_move(point(101.0, 25.0)));
        s.move_to(
            Annotation::test_rect(150.0, 0.0, 0.0, 50.0),
            Grip::Side(hit::Side::Right),
        );
        assert!(s.finish_move());
        assert_eq!(s.feedback_message(), None);
    }
}
