//! The controller: owns the state machine, one [`Surface`] per monitor and
//! the overlay windows, turns window callbacks into state changes, carries
//! out the commands the state emits, and pushes the result back into the
//! windows' properties.
//!
//! Everything runs on the Slint event loop. The only other thread is the
//! edge analysis, whose results come back through
//! `slint::invoke_from_event_loop` and a thread-local handle to the app.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use image::RgbaImage;
use ruler_core::analysis::Analysis;
use ruler_core::capture;
use ruler_core::clipboard::{self, Copied, Payload};
use ruler_core::color::{KernelCache, Sample};
use ruler_core::edges;
use ruler_core::geometry::{Point, Rect};
use ruler_core::hit::{Corner, End, Grip, Side};
use ruler_core::state::{
    format_distance, format_guide, format_size, placeable, shows_delta_breakdown, Annotation,
    AnnotationKind, Command, Control, Destructive, DragState, Guide, GuidePair, GuidePlacement,
    MeasuredTo, Mode, Moving, Orientation, RulerState, HELP_FADE, MODE_COUNT,
};
use slint::platform::Key;
use slint::winit_030::winit::window::CursorIcon;
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::analysis;
use crate::export::{self, Placement};
use crate::input::{self, Wheel};
use crate::surface::{LogicalRays, Snapping, Surface};
use crate::{AnnotationMark, Dial, Handle, MarkKind, Overlay, PointerShape, Rays};

/// Redraw interval while something animates (the edge preview and help
/// fades), while a session message is up, until it expires, and while a
/// discard is held.
const FRAME: Duration = Duration::from_millis(16);

pub type Shared = Rc<RefCell<App>>;

thread_local! {
    /// The running app, for work that finishes off the event loop and has
    /// to come back to it: `invoke_from_event_loop` closures must be `Send`,
    /// which the app itself is not.
    static APP: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn with_app(f: impl FnOnce(&mut App)) {
    // Cloned out first, so the thread-local is not borrowed while `f` runs.
    if let Some(app) = APP.with(|slot| slot.borrow().clone()) {
        f(&mut app.borrow_mut());
    }
}

pub struct App {
    state: RulerState,
    surfaces: Vec<Surface>,
    windows: Vec<Overlay>,
    /// Monitor the pointer is over, if any. Live marks are drawn only there.
    hovered: Option<usize>,
    /// Where the left button went down, for telling clicks from drags.
    press: Option<(usize, f32, f32)>,
    /// Where the right button went down, for telling a right-click, which
    /// removes an annotation, from a right drag.
    right_press: Option<RightPress>,
    /// The selection as it was before the current press, restored if the
    /// press turns out to be a confirming click.
    previous_drag: Option<DragState>,
    /// Where each window sits in the desktop's frame, by monitor, taken when
    /// an export press starts: what lets the export region span screens.
    export_layout: Vec<Option<Placement>>,
    /// The region whose image is being made, from its request until its copy
    /// ends. The export has disarmed by then, but the guide labels must stay
    /// where the drag put them until the snapshot is taken.
    image_region: Option<Rect>,
    wheel: Wheel,
    /// Sampling kernels, cached per radius.
    kernels: KernelCache,
    /// Thresholds for the next analysis; `None` derives them from the
    /// sensitivity. Only the command line sets this, for the first run.
    thresholds: Option<(u16, u16)>,
    /// Incremented per analysis request; results from older ones are stale.
    generation: u64,
    /// When the latest re-analysis landed, for the edge preview flash.
    preview_since: Option<Instant>,
    /// Rendered edge maps, built only once something shows them.
    edge_images: Vec<Option<slint::Image>>,
    /// Edges found across all monitors, for the sensitivity readout.
    edge_count: Option<usize>,
    /// Per-window models, kept and updated in place: replacing them would
    /// rebuild the rows, and a slider being dragged would lose its grab.
    dial_models: Vec<Rc<VecModel<Dial>>>,
    help_models: Vec<Rc<VecModel<SharedString>>>,
    /// Each window's placed annotations.
    annotation_models: Vec<Rc<VecModel<AnnotationMark>>>,
    /// The pointer shape each window was last given, set on the window as
    /// soon as it changes: see [`set_cursor`].
    pointer_shapes: Vec<PointerShape>,
    recompute_timer: Timer,
    frame_timer: Timer,
}

impl App {
    /// Takes ownership of the windows and surfaces, wires every window's
    /// callbacks, and starts the first analysis.
    pub fn start(
        mut state: RulerState,
        surfaces: Vec<Surface>,
        windows: Vec<Overlay>,
        thresholds: Option<(u16, u16)>,
    ) -> Shared {
        let count = surfaces.len();
        // The help stays up until it is dismissed, rather than timing out
        // before it has been read.
        state.help_auto_hide_at = None;
        let app = Rc::new(RefCell::new(App {
            state,
            surfaces,
            windows,
            hovered: None,
            press: None,
            right_press: None,
            previous_drag: None,
            export_layout: Vec::new(),
            image_region: None,
            wheel: Wheel::default(),
            kernels: KernelCache::new(),
            thresholds,
            generation: 0,
            preview_since: None,
            edge_images: vec![None; count],
            edge_count: None,
            dial_models: (0..count).map(|_| Rc::new(VecModel::default())).collect(),
            help_models: (0..count).map(|_| Rc::new(VecModel::default())).collect(),
            annotation_models: (0..count).map(|_| Rc::new(VecModel::default())).collect(),
            pointer_shapes: vec![PointerShape::Arrow; count],
            recompute_timer: Timer::default(),
            frame_timer: Timer::default(),
        }));
        APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));

        {
            let app = app.borrow();
            let tooltips: Vec<SharedString> = Mode::ALL
                .iter()
                .map(|mode| format!("{}  ({})", mode.label(), mode.digit()).into())
                .collect();
            for (monitor, window) in app.windows.iter().enumerate() {
                wire(window, monitor);
                window.set_mode_tooltips(ModelRc::new(VecModel::from(tooltips.clone())));
                window.set_dials(ModelRc::from(app.dial_models[monitor].clone()));
                window.set_help_lines(ModelRc::from(app.help_models[monitor].clone()));
                window.set_annotations(ModelRc::from(app.annotation_models[monitor].clone()));
            }
        }
        let mut started = app.borrow_mut();
        started.analyse();
        started.render();
        drop(started);
        app
    }

    // ------------------------------------------------------------- input

    fn pointer_moved(&mut self, monitor: usize, x: f32, y: f32) {
        if let Some(width) = self.window_logical_width(monitor) {
            self.surfaces[monitor].reconcile_scale(width);
        }
        if held_elsewhere(&self.state, monitor) {
            return;
        }
        self.hovered = Some(monitor);
        self.state.pointer = Some(Point { monitor, x, y });
        self.state.active_monitor = monitor;
        self.refresh_derived();
        // Unsnapped, and possibly outside the window, onto other screens:
        // the window keeps getting the moves of a press made on it.
        if self.state.export_drag.active {
            self.state.export_drag.end = (x, y);
        }
        self.render();
    }

    /// Recomputes what the current mode derives from the pointer: the
    /// snapped point and the container under it, and where the guide being
    /// placed would land, and the free corner of a rectangle being dragged,
    /// which follows the snapped point; and where the part of an annotation
    /// being moved lands, measured again there. Called whenever one of these
    /// may change without a pointer move too: a dial, a new edge map, the
    /// guides, Shift.
    fn refresh_derived(&mut self) {
        let Some(pointer) = self.state.pointer else {
            return;
        };
        let surface = &self.surfaces[pointer.monitor];
        let press = self.press.map(|(_, x, y)| (x, y));
        if let Some((annotation, grip)) =
            moved_by_pointer(&self.state, surface, &mut self.kernels, press, pointer)
        {
            self.state.move_to(annotation, grip);
        }
        // After the move: a moved guide moves what snaps.
        let guides = self.state.guides();
        let measured_to = self.state.measured_to();
        if let Some(guide) = &mut self.state.guide {
            let snapped = surface.snap_guide(
                guide.orientation,
                pointer.x,
                pointer.y,
                self.state.snap_distance,
            );
            guide.follow(pointer, snapped);
        }
        self.state.snapped = self
            .state
            .mode
            .snaps()
            .then(|| {
                let radius = self.state.snap_distance;
                surface.snap(pointer.x, pointer.y, radius, &guides, measured_to)
            })
            .flatten()
            .map(|(x, y)| Point {
                monitor: pointer.monitor,
                x,
                y,
            });
        self.state.container = (self.state.mode == Mode::Container)
            .then(|| surface.container_at(pointer.x, pointer.y))
            .flatten();
        self.state.sample = (self.state.mode == Mode::ColorPicker).then(|| {
            let ((x, y), sample) = surface.sample(
                &mut self.kernels,
                pointer.x,
                pointer.y,
                self.state.color_radius,
            );
            (
                Point {
                    monitor: pointer.monitor,
                    x,
                    y,
                },
                sample,
            )
        });
        self.state.drag.follow(self.placement());
    }

    /// Where something placed now would land: the snapped point when the
    /// cursor is near an edge, otherwise the pointer itself.
    fn placement(&self) -> Option<Point> {
        self.state.snapped.or(self.state.pointer)
    }

    /// The pointer went onto the panel or the session controls, or off
    /// them: what is hot changes, with no pointer move on the canvas.
    fn pointer_over_chrome_changed(&mut self) {
        self.render();
    }

    fn pointer_left(&mut self, monitor: usize) {
        if self.hovered == Some(monitor) {
            self.hovered = None;
            self.render();
        }
    }

    fn pointer_pressed(&mut self, monitor: usize, x: f32, y: f32) {
        // Starting a measurement is a sign the help has been read.
        self.dismiss_help();
        let at = Point { monitor, x, y };
        let target = press_target(&self.state, self.editing(), at);
        // Not even recorded, so that its release does nothing either.
        if target == PressTarget::Nothing {
            return;
        }
        self.press = Some((monitor, x, y));
        match target {
            PressTarget::Move => {
                self.state.start_move(at);
                self.render();
            }
            PressTarget::Export => {
                // The region is the screens' own pixels, so nothing snaps.
                self.state.export_drag = DragState::pressed(monitor, (x, y), (x, y));
                self.export_layout = self.lay_out_export(monitor);
                self.render();
            }
            PressTarget::Drag => {
                // Kept aside: if this press turns out to be a click, it
                // confirms the selection a previous drag left rather than
                // starting anew.
                self.previous_drag = Some(self.state.drag);
                let start = self
                    .placement()
                    .filter(|p| p.monitor == monitor)
                    .map_or((x, y), |p| (p.x, p.y));
                self.state.start_drag(monitor, start, (x, y));
                self.render();
            }
            // A guide and a click act on the release; nothing returned above.
            PressTarget::Guide | PressTarget::Click | PressTarget::Nothing => {}
        }
    }

    fn pointer_released(&mut self, monitor: usize, x: f32, y: f32) {
        let Some((pressed_on, px, py)) = self.press.take() else {
            return;
        };
        if self.state.moving().is_some() {
            // One undoable edit, made even if Ctrl went up since the press,
            // or none when the pointer did not travel.
            self.state.finish_move();
        } else {
            // Acting on release, not press: a click is only a click once the
            // button comes back up without the pointer having travelled.
            let click = pressed_on == monitor && input::is_click((px, py), (x, y));
            // The press was not made in the edit mode, or it would be a move
            // or not recorded: it finishes what it started, even if Ctrl went
            // down since.
            match press_target(&self.state, false, Point { monitor, x, y }) {
                PressTarget::Export => self.finish_export(click),
                PressTarget::Drag => self.finish_drag(click),
                PressTarget::Guide if click => self.state.place_guide(monitor),
                PressTarget::Click if click => self.click(monitor, x, y),
                PressTarget::Guide
                | PressTarget::Click
                | PressTarget::Move
                | PressTarget::Nothing => {}
            }
        }
        // A guide placed under the pointer snaps it at once.
        self.refresh_derived();
        self.process_commands();
        self.render();
    }

    /// The right button went down: the start of a right-click, or not; see
    /// [`right_click`].
    fn right_pressed(&mut self, monitor: usize, x: f32, y: f32) {
        self.right_press = Some(RightPress {
            monitor,
            x,
            y,
            during_left_press: self.press.is_some(),
        });
    }

    /// The right button came up: a right-click ([`right_click`]) removes
    /// the annotation under it, with or without Ctrl, when the annotations
    /// can be edited ([`RulerState::remove_at`]). Elsewhere it does nothing.
    fn right_released(&mut self, monitor: usize, x: f32, y: f32) {
        let Some(press) = self.right_press.take() else {
            return;
        };
        let Some(at) = right_click(press, (monitor, x, y), self.press.is_some()) else {
            return;
        };
        if self.state.remove_at(at) {
            // A removed guide no longer stops rays or catches snapping.
            self.refresh_derived();
            self.process_commands();
            self.render();
        }
    }

    /// Whether the edit mode is on; see [`edit_mode`].
    fn editing(&self) -> bool {
        edit_mode(
            &self.state,
            self.press.is_some(),
            self.image_region.is_some(),
        )
    }

    /// What the edit mode marks now; see [`edit_marks`].
    fn edit_marks(&self) -> EditMarks {
        let over_chrome = self
            .hovered
            .is_some_and(|monitor| self.windows[monitor].get_pointer_over_chrome());
        edit_marks(&self.state, self.editing(), self.hovered, over_chrome)
    }

    fn finish_drag(&mut self, click: bool) {
        let previous = self.previous_drag.take().unwrap_or_default();
        // In a session a selection is placed as soon as it is dragged, so a
        // click has nothing to confirm.
        if self.state.session {
            if !click {
                if let Some(rect) = self.state.drag.rect() {
                    self.annotate_rect(self.fitted(rect));
                }
            }
            self.state.drag = DragState::default();
            return;
        }
        if click {
            self.state.drag = previous;
            self.confirm_selection();
            return;
        }
        self.state.drag.active = false;
        self.state.drag.has_selection = true;
        if self.state.mode == Mode::ShrinkToFit {
            if let Some(rect) = self.state.drag.rect() {
                let shrunk = self.surfaces[rect.monitor].shrink(rect);
                self.state.drag.start = (shrunk.x, shrunk.y);
                self.state.drag.end = (shrunk.x + shrunk.width, shrunk.y + shrunk.height);
            }
        }
    }

    /// Copies the export region as an image: the whole screen under a click,
    /// or the dragged region, unless it is under a pixel on a side, which
    /// counts as a click too.
    ///
    /// The drag ends on a screen. If the layout puts its end on none, the
    /// layout is wrong: the region is then cut at the start screen's edge
    /// rather than stitched from misplaced screens.
    fn finish_export(&mut self, click: bool) {
        let start = self.state.export_drag.monitor;
        let Some(screen) = self.window_rect(start) else {
            self.state.cancel_export();
            return;
        };
        if !export::lands_on_a_window(&self.export_layout, start, self.state.export_drag.end) {
            eprintln!(
                "screen-ruler: the drag ended off every screen the image export knows the place \
                 of, so the image stops at the edge of the screen where the drag started"
            );
            self.export_layout = self.alone(&self.export_layout, start);
        }
        if click {
            self.state.export_region(screen);
        } else {
            self.state.finish_export(screen);
        }
    }

    /// `rect` as the current mode selects it: tightened onto its content in
    /// shrink-to-fit, as dragged otherwise.
    fn fitted(&self, rect: Rect) -> Rect {
        if self.state.mode == Mode::ShrinkToFit {
            self.surfaces[rect.monitor].shrink(rect)
        } else {
            rect
        }
    }

    /// Forgets the press in progress and the drag or selection it would
    /// finish, so that its release neither clicks, confirms nor places
    /// anything; a move in progress too ([`Self::cancel_move`]).
    fn cancel_drag(&mut self) {
        self.cancel_move();
        self.press = None;
        self.previous_drag = None;
        self.state.drag = DragState::default();
    }

    /// Puts the annotation being moved, if any, back where it was, and
    /// forgets the press that moves it, so that its release records nothing.
    /// A guide put back moves what snaps.
    fn cancel_move(&mut self) {
        if self.state.cancel_move() {
            self.press = None;
            self.refresh_derived();
        }
    }

    /// Copies a finished rectangle selection and quits. Quick mode only: a
    /// session places a selection as soon as it is dragged.
    fn confirm_selection(&mut self) {
        if self.state.drag.has_selection && !self.state.session {
            self.state.copy_and_quit(None);
        }
    }

    fn click(&mut self, monitor: usize, x: f32, y: f32) {
        if self.state.session {
            self.session_click(monitor, x, y);
            return;
        }
        match self.state.mode {
            Mode::Crosshair => {
                let size = self.rays_at(monitor, x, y).map(|r| r.size());
                self.state.copy_and_quit(size);
            }
            Mode::Container | Mode::ColorPicker => self.state.copy_and_quit(None),
            Mode::Distance => match self.state.distance_anchor {
                // The second point: measure to it and go.
                Some(anchor) if anchor.monitor == monitor => self.state.copy_and_quit(None),
                // The first point, or a new start on another monitor.
                _ => {
                    let anchor = self.placement().filter(|p| p.monitor == monitor);
                    self.state.set_distance_anchor(anchor);
                }
            },
            Mode::RectDrag | Mode::ShrinkToFit => {}
        }
    }

    /// A click in session mode places the current measurement as an
    /// annotation, instead of copying it and quitting.
    fn session_click(&mut self, monitor: usize, x: f32, y: f32) {
        match self.state.mode {
            Mode::Crosshair => {
                if let Some(rays) = self.rays_at(monitor, x, y) {
                    let kind = rays.crosshair((x, y), self.state.measured_to());
                    self.place(Point { monitor, x, y }, kind);
                }
            }
            Mode::Container => {
                if let Some(rect) = self.state.container.filter(|r| r.monitor == monitor) {
                    self.annotate_rect(rect);
                }
            }
            Mode::ColorPicker => {
                if let Some((at, sample)) = self
                    .state
                    .sample
                    .clone()
                    .filter(|(p, _)| p.monitor == monitor)
                {
                    let radius = self.state.color_radius;
                    self.place(at, AnnotationKind::Color { sample, radius });
                }
            }
            Mode::Distance => {
                let b = self.placement().filter(|p| p.monitor == monitor);
                match (self.state.distance_anchor, b) {
                    (Some(a), Some(b)) if a.monitor == monitor => {
                        if (a.x, a.y) == (b.x, b.y) {
                            // A zero-length distance measures nothing: A
                            // stays, so that B can be placed again.
                            self.state.show_feedback("Point B is on point A");
                        } else {
                            let kind = AnnotationKind::Distance {
                                to_x: b.x,
                                to_y: b.y,
                                measured_to: self.state.distance_measured_to(),
                            };
                            self.state.distance_anchor = None;
                            self.place(a, kind);
                        }
                    }
                    // The first point, or a new start on another monitor.
                    _ => self.state.set_distance_anchor(b),
                }
            }
            // Placed when the drag is released, in `finish_drag`.
            Mode::RectDrag | Mode::ShrinkToFit => {}
        }
    }

    /// Places an annotation at `at`.
    fn place(&mut self, at: Point, kind: AnnotationKind) {
        self.state.add_annotation(Annotation { at, kind });
    }

    /// Places a rectangle annotation, if it is [`placeable`].
    fn annotate_rect(&mut self, rect: Rect) {
        if !placeable(&rect) {
            return;
        }
        let at = Point {
            monitor: rect.monitor,
            x: rect.x,
            y: rect.y,
        };
        let kind = AnnotationKind::Rect {
            width: rect.width,
            height: rect.height,
            mode: self.state.mode,
            // Guides only for a rectangle dragged with Shift held at both
            // corners; a container or a shrunk one is found on the edges.
            measured_to: self.state.rect_measured_to(),
        };
        self.place(at, kind);
    }

    /// Enters session mode, or asks to leave it (held to confirm when that
    /// would discard annotations). Tab and the SESSION button.
    fn toggle_session(&mut self, via: Destructive) {
        if self.state.session {
            self.request_destructive(via);
        } else {
            self.state.enter_session();
            // A press, a drag or a selection waiting for its confirming click
            // belongs to quick mode: finished in the session, it would place
            // an annotation, and a selection would linger with a hint about
            // copying and quitting.
            self.cancel_drag();
        }
    }

    /// Starts placing a guide, or turns the one being placed: G and the
    /// Guide button. From quick mode this enters the session first.
    fn start_or_turn_guide(&mut self) {
        if self.state.guide.is_none() {
            // A press, a drag or a selection belongs to what came before:
            // released now, it would finish that instead of placing the guide.
            self.cancel_drag();
        }
        self.state.start_or_turn_guide();
        self.refresh_derived();
    }

    fn guide_clicked(&mut self) {
        self.start_or_turn_guide();
        self.process_commands();
        self.render();
    }

    /// Runs a destructive action, or starts holding it when it has to be
    /// held to confirm.
    fn request_destructive(&mut self, action: Destructive) {
        self.cancel_drag_if_session_export_or_guide_ends(|state| state.request_destructive(action));
    }

    /// Runs `change`, which may leave the session, disarm the image export
    /// or cancel the guide being placed. If it does any of these, the press
    /// in progress goes too: released in quick mode, it would leave a
    /// selection behind, or copy and quit, and released with the export
    /// disarmed or the guide cancelled, it would place an annotation.
    fn cancel_drag_if_session_export_or_guide_ends<R>(
        &mut self,
        change: impl FnOnce(&mut RulerState) -> R,
    ) -> R {
        let (session, armed) = (self.state.session, self.state.export_armed);
        let placing = self.state.guide.is_some();
        let result = change(&mut self.state);
        if self.state.session != session
            || (armed && !self.state.export_armed)
            || (placing && self.state.guide.is_none())
        {
            self.cancel_drag();
        }
        result
    }

    /// Ends a discard's hold without confirming it: the SESSION button was
    /// let go.
    fn release_destructive(&mut self) {
        self.state.release_destructive();
        self.render();
    }

    /// A key went up, `text` as Slint reports it.
    ///
    /// Any release ends a hold, not only the held key's: a release can
    /// report other text than its press (Shift+Tab gives Backtab, and the
    /// case or layout can change in between). Only Shift's own release ends
    /// guides only, so that letting go of C after Ctrl+Shift+C, with Shift
    /// still down, does not.
    fn key_released(&mut self, text: &str) {
        self.state.release_destructive();
        if is_shift(text) && self.state.release_guides_only() {
            self.refresh_derived();
        }
        // Ctrl let go ends the edit mode: the live measurement, derived all
        // along, shows again with the render below.
        if is_edit_key(text) {
            self.state.release_edit_key();
        }
        self.render();
    }

    /// The window lost the focus, and with it the releases of the keys held
    /// down, which go elsewhere: ends a hold, guides only and the edit mode.
    fn focus_lost(&mut self) {
        self.state.focus_lost();
        self.refresh_derived();
        self.render();
    }

    /// Confirms a discard once it has been held long enough, on the frame
    /// timer.
    fn advance_hold(&mut self) {
        self.cancel_drag_if_session_export_or_guide_ends(|state| {
            state.advance_hold(Instant::now())
        });
        self.process_commands();
    }

    /// The SESSION button went down. It acts on the press, not the click, so
    /// that holding it can confirm a discard.
    fn session_pressed(&mut self) {
        self.dismiss_help();
        self.toggle_session(Destructive::SessionButton);
        self.process_commands();
        self.render();
    }

    fn markdown_clicked(&mut self) {
        self.copy();
        self.process_commands();
        self.render();
    }

    /// Ctrl+C and the MD button: copies what [`copy_step`] says, then quits.
    fn copy(&mut self) {
        match copy_step(&self.state) {
            CopyStep::Ignore => self.state.show_feedback(MOVE_COPY_FEEDBACK),
            CopyStep::Annotations => {
                self.state.cancel_hold();
                self.state.copy_annotations();
            }
            CopyStep::Measurement => {
                let size = self.live_crosshair().map(|(_, rays)| rays.size());
                self.state.copy_and_quit(size);
            }
        }
    }

    fn image_clicked(&mut self) {
        self.toggle_export();
        self.process_commands();
        self.render();
    }

    /// Arms the image export, or disarms it: the IMG button, and
    /// Ctrl+Shift+C in a session. A press in progress goes, so that its
    /// release neither exports nor places anything.
    fn toggle_export(&mut self) {
        self.cancel_drag();
        self.state.toggle_export();
    }

    /// Switches mode, which disarms the image export: the number keys and
    /// the mode buttons.
    fn set_mode(&mut self, mode: Mode) {
        self.cancel_drag_if_session_export_or_guide_ends(|state| state.set_mode(mode));
        self.refresh_derived();
    }

    /// Undoes the last edit, which disarms the image export when it leaves
    /// no annotation. Returns false when there is nothing to undo.
    fn undo(&mut self) -> bool {
        self.cancel_drag_if_session_export_or_guide_ends(RulerState::undo)
    }

    /// Redoes the last undone edit, which disarms the image export when it
    /// removes the last annotation. Returns false when there is nothing to
    /// redo.
    fn redo(&mut self) -> bool {
        self.cancel_drag_if_session_export_or_guide_ends(RulerState::redo)
    }

    fn mode_clicked(&mut self, index: usize) {
        if let Some(mode) = Mode::from_index(index) {
            self.set_mode(mode);
            self.render();
        }
    }

    fn help_clicked(&mut self) {
        self.state.toggle_help();
        self.render();
    }

    /// The window manager asked to close a window: quits, or, with
    /// annotations to lose, holds while close requests keep coming, as from
    /// a held Alt+F4; see `CLOSE_HOLD_GAP`.
    fn close_requested(&mut self) {
        self.state.request_close();
        self.process_commands();
        self.render();
    }

    /// Fades the help out, when it is showing and not already fading.
    fn dismiss_help(&mut self) {
        if self.state.help_visible && self.state.help_auto_hide_at.is_none() {
            self.state.help_auto_hide_at = Some(Instant::now());
            self.animate();
            self.render();
        }
    }

    fn dial_changed(&mut self, index: usize, value: f32) {
        if let Some(&control) = self.state.controls().get(index) {
            self.state.set_control_value(control, value.round());
            self.refresh_derived();
            self.process_commands();
            self.render();
        }
    }

    fn wheel(&mut self, delta: f32) {
        let notches = self.wheel.feed(delta);
        if notches != 0 {
            self.state.adjust_by_wheel(notches as f32);
            // A new snap radius moves the snapped point right away.
            self.refresh_derived();
            self.process_commands();
            self.render();
        }
    }

    /// Returns whether the key was handled.
    fn key(&mut self, text: &str, ctrl: bool, shift: bool, repeat: bool) -> bool {
        let is = |key: Key| text == SharedString::from(key).as_str();
        if is_shift(text) {
            // Measures to guides only while held, in a session. Its repeats
            // change nothing.
            if self.state.hold_guides_only() {
                self.refresh_derived();
                self.render();
            }
            return self.state.session;
        }
        if is_edit_key(text) {
            // The edit mode shows while held, in a session. Its repeats
            // change nothing.
            if self.state.press_edit_key() {
                self.render();
            }
            return self.state.session;
        }
        let digit = text.parse::<usize>().ok().filter(|_| text.len() == 1);
        let quits = !ctrl && text.eq_ignore_ascii_case("q");
        // With Ctrl held, C can arrive as its control character U+0003.
        let is_c = text.eq_ignore_ascii_case("c") || text == "\u{3}";
        // In a session, Ctrl+Shift+C toggles the image export instead of
        // copying the Markdown.
        let exports = ctrl && shift && self.state.session && is_c;
        let copies = ctrl && !exports && is_c;
        let guides = !ctrl && text.eq_ignore_ascii_case("g");

        // A repeat must neither restart a hold, which would then never
        // complete, nor run an action again: with nothing to lose, a held
        // Tab would toggle the session on and off, and a held Esc would
        // leave the session, then quit. A held Ctrl+C would copy again and
        // again, a held Ctrl+Shift+C would arm and disarm the export, and a
        // held G would spin the guide between vertical and horizontal.
        let discards = is(Key::Tab) || is(Key::Escape) || quits;
        if repeat && (discards || copies || exports || guides) {
            return true;
        }

        let handled = if let Some(mode) = digit.and_then(Mode::from_digit).filter(|_| !ctrl) {
            self.set_mode(mode);
            true
        } else if is(Key::Escape) {
            match escape_step(&self.state) {
                EscapeStep::CancelMove => self.cancel_move(),
                EscapeStep::CancelGuide => {
                    self.cancel_drag();
                    self.state.cancel_guide();
                }
                EscapeStep::CancelExport => {
                    self.cancel_drag();
                    self.state.cancel_export();
                }
                EscapeStep::CancelDrag => self.cancel_drag(),
                EscapeStep::DropAnchor => self.state.distance_anchor = None,
                EscapeStep::DropSelection => self.state.drag.has_selection = false,
                EscapeStep::Discard => self.request_destructive(Destructive::Escape),
            }
            true
        } else if guides {
            self.start_or_turn_guide();
            true
        } else if is(Key::Tab) {
            self.toggle_session(Destructive::ToggleSession);
            true
        } else if self.state.session && (text.eq_ignore_ascii_case("z") || text == "\u{1a}") {
            // Ctrl+Z or Z undoes, Ctrl+Shift+Z redoes. A move in progress or
            // a half-placed distance goes first, as with Esc. With Ctrl held,
            // Z can arrive as its control character U+001A.
            match undo_step(&self.state, ctrl && shift) {
                UndoStep::CancelMove => self.cancel_move(),
                UndoStep::Redo => {
                    if !self.redo() {
                        self.state.show_feedback("Nothing to redo");
                    }
                }
                UndoStep::DropAnchor => self.state.distance_anchor = None,
                UndoStep::Undo => {
                    if !self.undo() {
                        self.state.show_feedback("Nothing to undo");
                    }
                }
            }
            // An undone or redone guide, placed or removed, moves what
            // snaps.
            self.refresh_derived();
            true
        } else if is(Key::Return) {
            if self.state.mode.is_rect_selection() {
                self.confirm_selection();
            }
            true
        } else if !ctrl && (text == "?" || text.eq_ignore_ascii_case("h")) {
            self.state.toggle_help();
            true
        } else if quits {
            self.request_destructive(Destructive::Quit);
            true
        } else if exports {
            self.toggle_export();
            true
        } else if copies {
            self.copy();
            true
        } else {
            false
        };
        self.process_commands();
        self.render();
        handled
    }

    // ---------------------------------------------------------- commands

    fn process_commands(&mut self) {
        for command in self.state.take_commands() {
            match command {
                Command::Quit => {
                    let _ = slint::quit_event_loop();
                }
                Command::CopyTextAndQuit(text) => {
                    let failure = report_copy(clipboard::copy_text(&text), Payload::Text);
                    match stay_open_message(failure, self.state.session) {
                        Some(message) => self.state.show_feedback(&message),
                        None => {
                            // Print the text, so the measurement can be
                            // scripted, and quit. On a quick-mode failure the
                            // windows close before a message could be read, so
                            // problems only go to stderr.
                            println!("{text}");
                            let _ = slint::quit_event_loop();
                        }
                    }
                }
                Command::Recompute => {
                    self.recompute_timer
                        .start(TimerMode::SingleShot, analysis::DEBOUNCE, || {
                            with_app(App::analyse)
                        });
                }
                Command::CopyImageAndQuit(rect) => self.schedule_image_copy(rect),
            }
        }
    }

    /// Snapshots every window `rect` covers, on the next turn of the event
    /// loop, cuts each one's part of `rect` out of its snapshot, and copies
    /// them stitched into one image. `rect` is on its monitor's window, in
    /// its logical px, and runs onto the other screens the export layout
    /// places.
    ///
    /// Deferred, because the snapshot renders the window, and rendering runs
    /// change handlers that call `with_app`: taken while the app is borrowed,
    /// as it is here, the snapshot would panic.
    fn schedule_image_copy(&mut self, rect: Rect) {
        self.image_region = Some(rect);
        // `export::composite` then uses the start screen alone.
        if export::leaves_out_overlapping_screens(rect, &self.export_layout) {
            eprintln!(
                "screen-ruler: two screens the image export places overlap, as mirrored \
                 displays do, so the image stops at the edge of the screen where the drag \
                 started"
            );
        }
        let Some(composite) = export::composite(rect, &self.export_layout) else {
            self.copy_image_and_quit(Err("the region is outside the window".to_string()));
            return;
        };
        // Weak handles: a window gone by then has nothing left to copy.
        let windows: Vec<_> = composite
            .parts
            .iter()
            .map(|part| {
                let window = self.windows[part.monitor].as_weak();
                let capture_size = self.surfaces[part.monitor].image.dimensions();
                (window, capture_size)
            })
            .collect();
        Timer::single_shot(Duration::ZERO, move || {
            let images = composite
                .parts
                .iter()
                .zip(&windows)
                .map(|(part, (window, capture_size))| {
                    let window = window.upgrade().ok_or("the window is gone")?;
                    snapshot_region(&window, part.region, *capture_size)
                })
                .collect::<Result<Vec<_>, String>>();
            let image = images.map(|images| export::stitch(&composite, &images));
            with_app(|app| app.copy_image_and_quit(image));
        });
    }

    /// Copies the export image, or reports why there is none, and quits,
    /// unless that failed: a session then stays open with the message.
    fn copy_image_and_quit(&mut self, image: Result<RgbaImage, String>) {
        self.image_region = None;
        let failure = match image {
            Ok(image) => report_copy(clipboard::copy_image(&image), Payload::Png),
            Err(e) => Some(report_image_failure(&e)),
        };
        match stay_open_message(failure, self.state.session) {
            Some(message) => {
                self.state.show_feedback(&message);
                self.render();
            }
            None => {
                let _ = slint::quit_event_loop();
            }
        }
    }

    // ---------------------------------------------------------- analysis

    fn analyse(&mut self) {
        self.generation += 1;
        let generation = self.generation;
        let thresholds = self
            .thresholds
            .take()
            .unwrap_or_else(|| edges::sensitivity_to_thresholds(self.state.sensitivity));
        let images = self.surfaces.iter().map(|s| s.image.clone()).collect();
        analysis::spawn(images, thresholds, move |maps| {
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|app| app.analysed(generation, maps));
            });
        });
    }

    fn analysed(&mut self, generation: u64, results: Vec<Analysis>) {
        if generation != self.generation {
            return;
        }
        let first = self.surfaces.iter().all(|s| s.edges.is_none());
        for ((surface, image), result) in self
            .surfaces
            .iter_mut()
            .zip(&mut self.edge_images)
            .zip(results)
        {
            surface.edges = Some(result.edges);
            surface.regions = Some(result.regions);
            *image = None;
        }
        self.edge_count = Some(
            self.surfaces
                .iter()
                .filter_map(|s| s.edges.as_ref())
                .map(|e| e.count())
                .sum(),
        );
        // Snapping and the container were derived from the old maps.
        self.refresh_derived();
        // Flash the new map, unless this is the start-up analysis nobody
        // asked to see.
        if !first {
            self.preview_since = Some(Instant::now());
            self.animate();
        }
        self.render();
    }

    /// Keeps frames coming while something fades (the edge preview, the
    /// start-up help), a session message is up, until it expires, or a
    /// discard is held; `tick` stops them once nothing does.
    fn animate(&mut self) {
        if !self.frame_timer.running() {
            self.frame_timer
                .start(TimerMode::Repeated, FRAME, || with_app(App::tick));
        }
    }

    fn tick(&mut self) {
        self.advance_hold();
        if let Some(since) = self.preview_since {
            if input::preview_finished(since.elapsed()) {
                self.preview_since = None;
            }
        }
        let help_fading = self.state.help_visible && self.state.help_auto_hide_at.is_some();
        if self.preview_since.is_none() && !help_fading && !self.session_needs_frames() {
            self.frame_timer.stop();
        }
        self.render();
    }

    /// Whether a discard is held, which frames confirm, or a session
    /// message is up. Messages expire on their own, so frames keep coming
    /// until they have, or they would stay on screen.
    fn session_needs_frames(&mut self) -> bool {
        self.state.holding()
            || self.state.destructive_prompt().is_some()
            || self.state.feedback_message().is_some()
    }

    // ------------------------------------------------------------ render

    /// The crosshair under the pointer, when it has something to show.
    fn live_crosshair(&self) -> Option<(Point, LogicalRays)> {
        let point = self.state.pointer?;
        if self.state.mode != Mode::Crosshair || self.hovered != Some(point.monitor) {
            return None;
        }
        let rays = self.rays_at(point.monitor, point.x, point.y)?;
        Some((point, rays))
    }

    /// The crosshair's rays at a point of `monitor`, stopped at the edges and
    /// guides, or at the guides only while Shift is held.
    fn rays_at(&self, monitor: usize, x: f32, y: f32) -> Option<LogicalRays> {
        let guides = self.state.guides();
        self.surfaces[monitor].rays_at(x, y, &guides, self.state.measured_to())
    }

    /// What `monitor`'s window should show right now.
    fn live(&self, monitor: usize) -> Live {
        let mut live = Live::default();
        let hovered = self.hovered == Some(monitor);
        let pointer = self.state.pointer.filter(|p| p.monitor == monitor);

        match live_layer(&self.state, self.editing()) {
            // While armed, the export replaces the measurement: only its
            // region shows, on every screen it covers, without a size, since
            // the image is what gets copied.
            LiveLayer::Export => {
                live.rect = self
                    .state
                    .export_drag
                    .rect()
                    .and_then(|r| export::region_on(r, &self.export_layout, monitor));
                if monitor == self.state.active_monitor {
                    live.hint = Some(
                        "Drag a region or click a screen to copy it as an image, then quit · Esc to cancel",
                    );
                }
                return live;
            }
            // While a guide is placed, its preview replaces the measurement:
            // the next click is the guide's.
            LiveLayer::Guide(guide) => {
                if let Some(at) = guide.at.filter(|at| hovered && at.monitor == monitor) {
                    let position = guide.orientation.position(at);
                    live.guide = Some(GuidePreview {
                        orientation: guide.orientation,
                        position,
                        snapped: guide.snapped,
                    });
                    live.chip = Some((format_guide(guide.orientation, position), at.x, at.y));
                }
                if monitor == self.state.active_monitor {
                    live.hint = Some(match guide.orientation {
                        Orientation::Vertical => {
                            "Click to place the guide · G to turn it horizontal · Esc to cancel"
                        }
                        Orientation::Horizontal => {
                            "Click to place the guide · G to turn it vertical · Esc to cancel"
                        }
                    });
                }
                return live;
            }
            // While a move is in progress, the moved annotation is its own
            // live mark.
            LiveLayer::Move(hint) => {
                if monitor == self.state.active_monitor {
                    live.hint = Some(hint);
                }
                return live;
            }
            // In the edit mode the measurement hides, so that it covers
            // neither the annotations nor the one highlighted.
            LiveLayer::Edit => {
                if monitor == self.state.active_monitor {
                    live.hint = Some(EDIT_HINT);
                }
                return live;
            }
            LiveLayer::Measurement => {}
        }

        // Measuring to guides only needs no edges, so it never waits for them.
        let guides_only = self.state.measured_to() == MeasuredTo::GuidesOnly;
        let analysing = hovered && self.surfaces[monitor].edges.is_none() && !guides_only;
        if analysing && self.state.mode.needs_edges() {
            if let Some(p) = pointer {
                live.chip = Some(("Detecting edges…".to_string(), p.x, p.y));
            }
            return live;
        }

        match self.state.mode {
            Mode::Crosshair => {
                if let Some((p, rays)) = self.live_crosshair().filter(|(p, _)| p.monitor == monitor)
                {
                    live.crosshair = Some((p.x, p.y, rays));
                    live.chip = Some((self.state.measurement_text(Some(rays.size())), p.x, p.y));
                }
            }
            Mode::RectDrag | Mode::ShrinkToFit => {
                let drag = &self.state.drag;
                if let Some(rect) = drag.rect().filter(|r| r.monitor == monitor) {
                    live.rect = Some(rect);
                    live.chip = Some((format_size(rect.width, rect.height), rect.x, rect.y));
                    if drag.has_selection && !drag.active {
                        live.hint = Some("Click or press Enter to copy · Esc to cancel");
                    }
                }
            }
            Mode::Container => {
                if let Some(rect) = self
                    .state
                    .container
                    .filter(|r| hovered && r.monitor == monitor)
                {
                    live.rect = Some(rect);
                    live.chip = Some((format_size(rect.width, rect.height), rect.x, rect.y));
                }
            }
            Mode::ColorPicker => {
                if let Some((p, sample)) = self
                    .state
                    .sample
                    .as_ref()
                    .filter(|(p, _)| hovered && p.monitor == monitor)
                {
                    live.color = Some(ColorMark {
                        x: p.x,
                        y: p.y,
                        radius: self.state.color_radius,
                        swatch: swatch(sample),
                        text: notations(sample),
                    });
                }
            }
            Mode::Distance => {
                let a = self.state.distance_anchor.filter(|a| a.monitor == monitor);
                let b = self.placement().filter(|b| hovered && b.monitor == monitor);
                if let (Some(a), Some(b)) = (a, b) {
                    let mark = DistanceMark::between((a.x, a.y), (b.x, b.y));
                    live.chip = Some((self.state.measurement_text(None), mark.mid.0, mark.mid.1));
                    live.chip_offset = mark.chip_offset;
                    live.distance = Some(mark);
                }
            }
        }

        // Always shown in the snapping modes, so the first point of a
        // two-point measurement can be aimed before anything snaps.
        if hovered && self.state.mode.snaps() {
            live.snapped = self.state.snapped.is_some();
            live.snap = self
                .placement()
                .filter(|p| p.monitor == monitor)
                .map(|p| (p.x, p.y));
        }
        // Until the first analysis lands no edge snaps; say so, unless a
        // measurement in progress already has the chip.
        if analysing && self.state.mode.snaps() && live.chip.is_none() {
            if let Some(p) = pointer {
                live.chip = Some(("Detecting edges…".to_string(), p.x, p.y));
            }
        }
        // Where the other hints go, as it is a state held like the guide
        // being placed: the chip stays the measurement, which is copied.
        if guides_only && monitor == self.state.active_monitor && live.hint.is_none() {
            live.hint = Some(GUIDES_ONLY_HINT);
        }
        live
    }

    fn render(&mut self) {
        let opacity = input::edges_opacity(
            self.state.debug_edges,
            self.preview_since.map(|t| t.elapsed()),
        );
        let dragging = self.state.drag.active || self.state.export_drag.active;
        let (help, help_visible) = input::help_opacity(
            self.state.help_visible,
            self.state.help_auto_hide_at,
            HELP_FADE,
            Instant::now(),
        );
        if !help_visible && self.state.help_visible {
            // Faded out: hidden for good, until toggled back.
            self.state.help_visible = false;
            self.state.help_auto_hide_at = None;
        }
        let pairs = self.state.guide_pairs();
        let guides = self.state.guides();
        let edit = self.edit_marks();
        let prompt = self.state.destructive_prompt().unwrap_or_default();
        let progress = self.state.hold_progress(Instant::now());
        let feedback = self.state.feedback_message().unwrap_or_default();
        if self.session_needs_frames() {
            self.animate();
        }

        for monitor in 0..self.windows.len() {
            let live = self.live(monitor);
            let window = &self.windows[monitor];

            window.set_edges_opacity(opacity);
            if opacity > 0.0 {
                if let (None, Some(map)) =
                    (&self.edge_images[monitor], &self.surfaces[monitor].edges)
                {
                    let image = analysis::edge_image(map, &self.surfaces[monitor].image);
                    window.set_edges(image.clone());
                    self.edge_images[monitor] = Some(image);
                }
            }

            window.set_show_crosshair(live.crosshair.is_some());
            if let Some((x, y, rays)) = live.crosshair {
                window.set_cursor_x(x);
                window.set_cursor_y(y);
                window.set_rays(Rays {
                    north: rays.north,
                    south: rays.south,
                    west: rays.west,
                    east: rays.east,
                });
            }

            window.set_show_rect(live.rect.is_some());
            // Eased when the rect jumps (a new container, a shrink), exact
            // while it follows a drag.
            window.set_rect_animated(!dragging);
            if let Some(rect) = live.rect {
                window.set_rect_x(rect.x);
                window.set_rect_y(rect.y);
                window.set_rect_width(rect.width);
                window.set_rect_height(rect.height);
            }

            window.set_show_snap(live.snap.is_some());
            window.set_snap_snapped(live.snapped);
            if let Some((x, y)) = live.snap {
                window.set_snap_x(x);
                window.set_snap_y(y);
            }

            window.set_show_color(live.color.is_some());
            if let Some(color) = &live.color {
                window.set_color_x(color.x);
                window.set_color_y(color.y);
                window.set_color_radius(color.radius);
                window.set_color_swatch(color.swatch);
                window.set_color_text(color.text.clone());
            }

            window.set_show_guide(live.guide.is_some());
            if let Some(guide) = live.guide {
                window.set_guide_vertical(guide.orientation == Orientation::Vertical);
                window.set_guide_position(guide.position);
                window.set_guide_snapped(guide.snapped);
            }

            window.set_show_distance(live.distance.is_some());
            if let Some(distance) = &live.distance {
                window.set_distance_ax(distance.a.0);
                window.set_distance_ay(distance.a.1);
                window.set_distance_bx(distance.b.0);
                window.set_distance_by(distance.b.1);
                window.set_distance_legs(distance.legs);
                let (dx, dy) = distance.leg_texts();
                window.set_distance_dx(dx);
                window.set_distance_dy(dy);
            }

            window.set_chip_offset_x(live.chip_offset.0);
            window.set_chip_offset_y(live.chip_offset.1);
            match live.chip {
                Some((text, x, y)) => {
                    window.set_chip_text(text.into());
                    window.set_chip_x(x);
                    window.set_chip_y(y);
                }
                None => window.set_chip_text(SharedString::new()),
            }
            window.set_hint_text(live.hint.unwrap_or_default().into());
            let shape = edit.pointer_shape_on(monitor);
            window.set_pointer_shape(shape);
            if self.pointer_shapes[monitor] != shape {
                self.pointer_shapes[monitor] = shape;
                set_cursor(window, shape);
            }

            window.set_session(self.state.session);
            window.set_export_armed(self.state.export_armed);
            window.set_placing_guide(self.state.guide.is_some());
            window.set_guide_tooltip(guide_tooltip(self.state.guide).into());
            if let Some(screen) = self.window_rect(monitor) {
                let region = self.export_region_on(monitor);
                let font = ChipFont::of(window);
                let placed =
                    placed_marks(&self.state.annotations, monitor, screen, region, font, edit);
                // Drawn with the annotations, so the image export has them.
                let part = export_part(screen, region);
                let shown: Vec<GuidePair> = pairs
                    .iter()
                    .filter(|pair| pair.monitor == monitor && shows_bracket(pair, part))
                    .copied()
                    .collect();
                let own_guides: Vec<Guide> = guides
                    .iter()
                    .filter(|guide| guide.monitor == monitor)
                    .copied()
                    .collect();
                let frame = part.unwrap_or(screen);
                let places = lay_out_brackets(&shown, &own_guides, frame, font);
                let brackets = shown
                    .iter()
                    .zip(places)
                    .filter_map(|(pair, place)| place.map(|place| bracket_mark(pair, place)));
                sync(
                    &self.annotation_models[monitor],
                    placed.into_iter().chain(brackets).collect(),
                );
            }
            window.set_prompt_text(prompt.into());
            window.set_prompt_progress(progress);
            window.set_feedback_text(feedback.as_str().into());

            let chrome = monitor == self.state.active_monitor;
            window.set_show_chrome(chrome);
            if chrome {
                window.set_mode(self.state.mode.index() as i32);
                window.set_help_opacity(help);
                window.set_help_visible(self.state.help_visible);
                sync(&self.dial_models[monitor], self.dials());
                sync(
                    &self.help_models[monitor],
                    help_lines(self.state.mode, self.state.session),
                );
            }
        }
    }

    /// The dials in effect, as the panel shows them: the current mode's, or
    /// a guide's while one is placed.
    fn dials(&self) -> Vec<Dial> {
        self.state
            .controls()
            .iter()
            .map(|&control| {
                let value = self.state.control_value(control);
                let readout = match (control, self.edge_count) {
                    (Control::Sensitivity, Some(edges)) => {
                        format!("{}  ·  {edges} edges", value.round())
                    }
                    (Control::Sensitivity, None) => format!("{}", value.round()),
                    _ => format!("{} px", value.round()),
                };
                Dial {
                    title: control.title().into(),
                    value,
                    max: control.max(),
                    readout: readout.into(),
                }
            })
            .collect()
    }

    /// The whole of `monitor`'s window, in its logical px.
    fn window_rect(&self, monitor: usize) -> Option<Rect> {
        let window = self.windows.get(monitor)?.window();
        let size = window.size().to_logical(window.scale_factor());
        Some(Rect {
            monitor,
            x: 0.0,
            y: 0.0,
            width: size.width,
            height: size.height,
        })
    }

    /// The image export's region on `monitor`'s window, in its logical px,
    /// while one is dragged or its image is being made: where the guides that
    /// cross it put their labels, so that the labels are in the image.
    fn export_region_on(&self, monitor: usize) -> Option<Rect> {
        let dragged = self
            .state
            .export_armed
            .then(|| self.state.export_drag.rect())
            .flatten();
        let region = self.image_region.or(dragged)?;
        export::region_on(region, &self.export_layout, monitor)
    }

    fn window_logical_width(&self, monitor: usize) -> Option<f32> {
        let window = self.windows.get(monitor)?.window();
        let width = window.size().to_logical(window.scale_factor()).width;
        (width > 0.0).then_some(width)
    }

    // ------------------------------------------------------ export layout

    /// Where each window sits in the desktop's frame, for an export pressed
    /// on `start`'s window, by monitor.
    ///
    /// A window winit cannot tell the monitor of is left out. If that is the
    /// start window, it cannot be related to any other, so it stands alone:
    /// the region is then cut at its edge.
    fn lay_out_export(&mut self, start: usize) -> Vec<Option<Placement>> {
        // The capture scale of a window the pointer has not been over yet
        // is still the capture backend's guess.
        for monitor in 0..self.windows.len() {
            if let Some(width) = self.window_logical_width(monitor) {
                self.surfaces[monitor].reconcile_scale(width);
            }
        }
        let logical = capture::desktop_frame_is_logical();
        let layout: Vec<_> = (0..self.windows.len())
            .map(|monitor| self.frame_placement(monitor, logical))
            .collect();
        if layout.get(start).copied().flatten().is_some() {
            layout
        } else {
            self.alone(&layout, start)
        }
    }

    /// `layout` with only `start`'s window left in it, placed on its own if
    /// it has no place: that cuts the region at the start screen's edge.
    fn alone(&self, layout: &[Option<Placement>], start: usize) -> Vec<Option<Placement>> {
        let placement = layout
            .get(start)
            .copied()
            .flatten()
            .or_else(|| self.standalone_placement(start));
        (0..self.windows.len())
            .map(|monitor| placement.filter(|_| monitor == start))
            .collect()
    }

    /// Where `monitor`'s window sits in the desktop's frame, from the
    /// monitor winit says it is on. `logical` is whether that frame is in
    /// logical px ([`capture::desktop_frame_is_logical`]).
    fn frame_placement(&self, monitor: usize, logical: bool) -> Option<Placement> {
        let window = self.windows.get(monitor)?.window();
        let (origin, system_scale) = window
            .with_winit_window(|winit_window| {
                let screen = winit_window.current_monitor()?;
                let position = screen.position();
                let (x, y) = (f64::from(position.x), f64::from(position.y));
                let origin = if logical {
                    // winit reports a logical layout scaled by the
                    // monitor's own factor; dividing it back gives it.
                    let factor = screen.scale_factor();
                    (factor.is_finite() && factor > 0.0)
                        .then(|| ((x / factor) as f32, (y / factor) as f32))?
                } else {
                    (x as f32, y as f32)
                };
                // The window system's scale, which `SLINT_SCALE_FACTOR`
                // leaves as it is while it overrides the window's.
                Some((origin, winit_window.scale_factor() as f32))
            })
            .flatten()?;
        let units = export::frame_units(logical, window.scale_factor(), system_scale);
        self.placement_at(monitor, origin, units)
    }

    /// A place for `monitor`'s window with no relation to any other: at the
    /// frame's origin, one unit per logical px.
    fn standalone_placement(&self, monitor: usize) -> Option<Placement> {
        self.placement_at(monitor, (0.0, 0.0), 1.0)
    }

    /// `monitor`'s window at `origin` in the frame, with `units` frame units
    /// per logical px.
    fn placement_at(&self, monitor: usize, origin: (f32, f32), units: f32) -> Option<Placement> {
        let window = self.windows.get(monitor)?.window();
        let size = window.size().to_logical(window.scale_factor());
        let capture_scale = self.surfaces.get(monitor)?.geometry.sanitised_scale();
        Some(Placement {
            origin,
            units,
            density: capture_scale / units,
            size: (size.width, size.height),
        })
    }
}

/// What the left button acts on, from its press to its release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PressTarget {
    /// The armed image export: a drag picks a region, a click a screen.
    Export,
    /// The guide being placed: a click places it, whatever the mode.
    Guide,
    /// A rectangle mode's drag.
    Drag,
    /// A click mode's measurement.
    Click,
    /// A part of a placed annotation, in the edit mode: a drag moves it.
    Move,
    /// Nothing: a press in the edit mode on no part that moves.
    Nothing,
}

/// What a press at `at` acts on now, given whether the edit mode
/// ([`edit_mode`]) is on. In the edit mode it places nothing: it moves the
/// part of an annotation under it ([`RulerState::grip_at`]), unless that is
/// none or a distance's connector. Otherwise the export and the guide come
/// before the mode: each takes the next click over from it until it is done
/// or cancelled.
fn press_target(state: &RulerState, editing: bool, at: Point) -> PressTarget {
    if editing {
        match state.grip_at(at) {
            Some((_, grip)) if grip.moves() => PressTarget::Move,
            _ => PressTarget::Nothing,
        }
    } else if state.export_armed {
        PressTarget::Export
    } else if state.guide.is_some() {
        PressTarget::Guide
    } else if state.mode.is_rect_selection() {
        PressTarget::Drag
    } else {
        PressTarget::Click
    }
}

/// Where the right button went down, and whether a left press was in
/// progress then.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RightPress {
    monitor: usize,
    x: f32,
    y: f32,
    during_left_press: bool,
}

/// The point a right button `press` released at `release` (monitor, x, y)
/// clicks, when it is a right-click: released on the monitor it was pressed
/// on without travel, as a left click is, and with no left press in progress
/// at the press or at the release. `None` otherwise.
fn right_click(
    press: RightPress,
    release: (usize, f32, f32),
    left_pressing: bool,
) -> Option<Point> {
    let (monitor, x, y) = release;
    let click = press.monitor == monitor && input::is_click((press.x, press.y), (x, y));
    (click && !press.during_left_press && !left_pressing).then_some(Point { monitor, x, y })
}

/// Whether the edit mode is on: the state's edit mode ([`RulerState::editing`]),
/// unless a left press is in progress (`pressing`), which finishes first, or
/// the export's image is being made (`making_image`), whose snapshot must not
/// hold the highlight or the handles. A move in progress is a left press: it
/// keeps its own marks ([`edit_marks`]) until it ends.
fn edit_mode(state: &RulerState, pressing: bool, making_image: bool) -> bool {
    state.editing() && !pressing && !making_image
}

/// Whether the annotation being moved follows the pointer, at `pointer`,
/// the left press having been at `press`: once the pointer has travelled
/// past a click's reach, and from then on even if it comes back, on the
/// annotation's own monitor only. Until then a press and release is a click,
/// which moves nothing, not even onto a nearby edge.
fn move_follows(moving: &Moving, press: Option<(f32, f32)>, pointer: Point) -> bool {
    let travelled = moving.travelled
        || press.is_some_and(|press| !input::is_click(press, (pointer.x, pointer.y)));
    travelled && pointer.monitor == moving.before.at.monitor
}

/// What the edit mode marks: the monitor whose annotations show their
/// handles, and the annotation, by index, and its part that are hot. The hot
/// annotation is highlighted, its hot part's handle is filled, and the
/// pointer shows which way that part moves.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct EditMarks {
    handles_on: Option<usize>,
    hot: Option<(usize, Grip)>,
    /// The monitor of the hot annotation: the window whose pointer shape
    /// changes.
    hot_on: Option<usize>,
}

impl EditMarks {
    /// The pointer's shape on `monitor`'s window: which way the hot part
    /// moves there, the arrow elsewhere.
    fn pointer_shape_on(&self, monitor: usize) -> PointerShape {
        match self.hot {
            Some((_, grip)) if self.hot_on == Some(monitor) => pointer_shape(grip),
            _ => PointerShape::Arrow,
        }
    }
}

/// What the edit mode marks now ([`EditMarks`]). While a move is in progress,
/// the moved annotation and the part dragged, whether Ctrl is still held or
/// not. Otherwise, in the edit mode (`editing`, see [`edit_mode`]), the
/// annotations on the `hovered` monitor, and the part under the pointer
/// there, which a drag would move and a right-click would remove with its
/// annotation, unless the pointer is `over_chrome`, the panel or the session
/// controls, whose buttons take its presses. Nothing outside the edit mode.
fn edit_marks(
    state: &RulerState,
    editing: bool,
    hovered: Option<usize>,
    over_chrome: bool,
) -> EditMarks {
    if let Some(moving) = state.moving() {
        let monitor = moving.before.at.monitor;
        return EditMarks {
            handles_on: Some(monitor),
            hot: Some((moving.index, moving.grip_now)),
            hot_on: Some(monitor),
        };
    }
    if !editing {
        return EditMarks::default();
    }
    let pointer = state
        .pointer
        .filter(|p| Some(p.monitor) == hovered && !over_chrome);
    EditMarks {
        handles_on: hovered,
        hot: pointer.and_then(|p| state.grip_at(p)),
        hot_on: pointer.map(|p| p.monitor),
    }
}

/// The pointer's shape over `grip`: which way it moves. Left and right on a
/// vertical side or guide, up and down on a horizontal one, along the
/// diagonal through a corner, all ways on a point or a distance's end, and
/// the arrow on a distance's connector, which moves nothing.
fn pointer_shape(grip: Grip) -> PointerShape {
    match grip {
        Grip::Point | Grip::End(_) => PointerShape::Move,
        Grip::Side(Side::Left | Side::Right) | Grip::Line(Orientation::Vertical) => {
            PointerShape::Ew
        }
        Grip::Side(Side::Top | Side::Bottom) | Grip::Line(Orientation::Horizontal) => {
            PointerShape::Ns
        }
        Grip::Corner(Corner::TopLeft | Corner::BottomRight) => PointerShape::Nwse,
        Grip::Corner(Corner::TopRight | Corner::BottomLeft) => PointerShape::Nesw,
        Grip::Connector => PointerShape::Arrow,
    }
}

/// The handle that marks `grip`, filled while it is hot. A guide's line and
/// a distance's connector have none.
fn handle(grip: Grip) -> Handle {
    match grip {
        Grip::Point => Handle::Point,
        Grip::End(End::A) => Handle::A,
        Grip::End(End::B) => Handle::B,
        Grip::Side(Side::Left) => Handle::Left,
        Grip::Side(Side::Top) => Handle::Top,
        Grip::Side(Side::Right) => Handle::Right,
        Grip::Side(Side::Bottom) => Handle::Bottom,
        Grip::Corner(Corner::TopLeft) => Handle::TopLeft,
        Grip::Corner(Corner::TopRight) => Handle::TopRight,
        Grip::Corner(Corner::BottomRight) => Handle::BottomRight,
        Grip::Corner(Corner::BottomLeft) => Handle::BottomLeft,
        Grip::Line(_) | Grip::Connector => Handle::None,
    }
}

/// What a window shows over the placed annotations, besides the session's
/// messages.
#[derive(Clone, Copy, Debug, PartialEq)]
enum LiveLayer {
    /// The armed image export's region and hint.
    Export,
    /// The preview of the guide being placed, and its hint.
    Guide(GuidePlacement),
    /// A move's hint alone: the moved annotation is drawn with the others.
    Move(&'static str),
    /// The edit mode's hint alone: see [`edit_mode`].
    Edit,
    /// The current mode's live measurement.
    Measurement,
}

/// What a window shows now, given whether the edit mode is on. The export
/// and the guide come first, as each takes the next click over; the edit
/// mode and a move are never on with them. A move keeps the live measurement
/// hidden, as the edit mode it starts in does, even once Ctrl is let go.
fn live_layer(state: &RulerState, editing: bool) -> LiveLayer {
    if state.export_armed {
        LiveLayer::Export
    } else if let Some(guide) = state.guide {
        LiveLayer::Guide(guide)
    } else if let Some(moving) = state.moving() {
        LiveLayer::Move(move_hint(moving, state.move_measured_to()))
    } else if editing {
        LiveLayer::Edit
    } else {
        LiveLayer::Measurement
    }
}

/// What one press of Esc undoes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EscapeStep {
    /// Put the annotation being moved back where it was.
    CancelMove,
    CancelGuide,
    CancelExport,
    CancelDrag,
    DropAnchor,
    DropSelection,
    /// Leave the session, or quit: held to confirm when that would discard
    /// annotations.
    Discard,
}

/// Esc steps back one level at a time: a move in progress, the guide being
/// placed, the image export, a drag in progress, a half-placed distance or a
/// pending selection, before leaving. A move is never on with the guide or
/// the export, which each cancel it, but it goes first all the same: it is
/// the press in progress.
fn escape_step(state: &RulerState) -> EscapeStep {
    if state.moving().is_some() {
        EscapeStep::CancelMove
    } else if state.guide.is_some() {
        EscapeStep::CancelGuide
    } else if state.export_armed {
        EscapeStep::CancelExport
    } else if state.drag.active {
        EscapeStep::CancelDrag
    } else if state.distance_anchor.is_some() {
        EscapeStep::DropAnchor
    } else if state.drag.has_selection {
        EscapeStep::DropSelection
    } else {
        EscapeStep::Discard
    }
}

/// What one press of Z or Ctrl+Z, or Ctrl+Shift+Z (`redo`), does in a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UndoStep {
    /// Put the annotation being moved back where it was, and nothing more.
    CancelMove,
    Redo,
    /// Drop the half-placed distance's point A.
    DropAnchor,
    Undo,
}

/// A move in progress goes first, as with Esc: undoing an edit under it
/// would be undoing something the user is not looking at. Then a redo, or a
/// half-placed distance before the edits it is not part of.
fn undo_step(state: &RulerState, redo: bool) -> UndoStep {
    if state.moving().is_some() {
        UndoStep::CancelMove
    } else if redo {
        UndoStep::Redo
    } else if state.distance_anchor.is_some() {
        UndoStep::DropAnchor
    } else {
        UndoStep::Undo
    }
}

/// What Ctrl+C, or the MD button, copies now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyStep {
    /// Nothing, while a move is in progress: the moved annotation is
    /// neither where it was nor dropped yet. Says so ([`MOVE_COPY_FEEDBACK`]).
    Ignore,
    /// Every annotation as Markdown, in a session.
    Annotations,
    /// The live measurement, in quick mode.
    Measurement,
}

/// See [`CopyStep`].
fn copy_step(state: &RulerState) -> CopyStep {
    if state.moving().is_some() {
        CopyStep::Ignore
    } else if state.session {
        CopyStep::Annotations
    } else {
        CopyStep::Measurement
    }
}

/// The feedback when Ctrl+C is ignored during a move.
const MOVE_COPY_FEEDBACK: &str = "Drop the annotation first, then copy";

/// Whether a pointer move on `monitor`'s window is ignored: while a drag, an
/// export drag or a move belongs to another monitor. Another window's
/// coordinates are in a different space, so they cannot extend it; a moved
/// part stays on its annotation's monitor, where it was last.
fn held_elsewhere(state: &RulerState, monitor: usize) -> bool {
    let drag = state.drag.active && state.drag.monitor != monitor;
    let export = state.export_drag.active && state.export_drag.monitor != monitor;
    let moving = state
        .moving()
        .is_some_and(|moving| moving.before.at.monitor != monitor);
    drag || export || moving
}

/// The annotation being moved, with its dragged part where the pointer, at
/// `pointer`, puts it on `surface`, its monitor, and the grip on it there;
/// the left press was at `press`. It snaps with the snap distance, onto the
/// guides, and onto what the move measures to
/// ([`RulerState::move_measured_to`], not the current mode's). `None` when
/// no move is in progress, when it does not follow the pointer yet
/// ([`move_follows`]), or when the part cannot land there.
fn moved_by_pointer(
    state: &RulerState,
    surface: &Surface,
    kernels: &mut KernelCache,
    press: Option<(f32, f32)>,
    pointer: Point,
) -> Option<(Annotation, Grip)> {
    let moving = state.moving()?;
    if !move_follows(moving, press, pointer) {
        return None;
    }
    let guides = state.guides();
    let snapping = Snapping {
        radius: state.snap_distance,
        guides: &guides,
        measured_to: state.move_measured_to(),
    };
    let to = (pointer.x, pointer.y);
    surface.move_annotation(kernels, &moving.before, moving.grip, to, &snapping)
}

/// Snapshots `window` with only its screenshot and placed annotations drawn,
/// and cuts `rect`, its part of the export region, out of it at the
/// resolution of the screen's capture, `capture_size` device px.
///
/// Never called while the app is borrowed: see `App::schedule_image_copy`.
fn snapshot_region(
    window: &Overlay,
    rect: Rect,
    capture_size: (u32, u32),
) -> Result<RgbaImage, String> {
    window.set_snapshot(true);
    let snapshot = window.window().take_snapshot();
    window.set_snapshot(false);
    let snapshot = snapshot.map_err(|e| format!("cannot take a snapshot of the window: {e}"))?;
    let scale = window.window().scale_factor();
    export::image(&snapshot, rect, scale, capture_size)
        .ok_or_else(|| "the region is outside the window".to_string())
}

/// Shows `shape` as `window`'s pointer at once. The canvas's `mouse-cursor`
/// takes it too, but Slint applies that only while it handles a pointer
/// event: a change made from the keyboard, Ctrl pressed or let go, Esc or Z
/// during a move, would otherwise show only once the pointer moves. Slint
/// then sets the same shape again, so the two never disagree.
fn set_cursor(window: &Overlay, shape: PointerShape) {
    let icon = cursor_icon(shape);
    window
        .window()
        .with_winit_window(|winit| winit.set_cursor(icon));
}

/// The window system's cursor for `shape`, as the canvas's `mouse-cursor`
/// maps it in `overlay.slint`, and Slint's winit backend maps that.
fn cursor_icon(shape: PointerShape) -> CursorIcon {
    match shape {
        PointerShape::Arrow => CursorIcon::Default,
        PointerShape::Move => CursorIcon::Move,
        PointerShape::Ew => CursorIcon::EwResize,
        PointerShape::Ns => CursorIcon::NsResize,
        PointerShape::Nwse => CursorIcon::NwseResize,
        PointerShape::Nesw => CursorIcon::NeswResize,
    }
}

/// Routes one window's callbacks to the app, tagged with its monitor.
fn wire(window: &Overlay, monitor: usize) {
    window.on_pointer_moved(move |x, y| with_app(|app| app.pointer_moved(monitor, x, y)));
    window.on_pointer_pressed(move |x, y| with_app(|app| app.pointer_pressed(monitor, x, y)));
    window.on_pointer_released(move |x, y| with_app(|app| app.pointer_released(monitor, x, y)));
    window.on_pointer_left(move || with_app(|app| app.pointer_left(monitor)));
    window.on_pointer_over_chrome_changed(|| with_app(App::pointer_over_chrome_changed));
    window.on_right_pressed(move |x, y| with_app(|app| app.right_pressed(monitor, x, y)));
    window.on_right_released(move |x, y| with_app(|app| app.right_released(monitor, x, y)));
    window.on_wheel(|delta| with_app(|app| app.wheel(delta)));
    window.on_mode_clicked(|index| with_app(|app| app.mode_clicked(index as usize)));
    window.on_dial_changed(|index, value| with_app(|app| app.dial_changed(index as usize, value)));
    window.on_help_clicked(|| with_app(App::help_clicked));
    window.on_help_hovered(|| with_app(App::dismiss_help));
    window.on_session_pressed(|| with_app(App::session_pressed));
    window.on_session_released(|| with_app(App::release_destructive));
    window.on_markdown_clicked(|| with_app(App::markdown_clicked));
    window.on_image_clicked(|| with_app(App::image_clicked));
    window.on_guide_clicked(|| with_app(App::guide_clicked));
    window.on_key(|text, ctrl, shift, repeat| {
        let mut handled = false;
        with_app(|app| handled = app.key(&text, ctrl, shift, repeat));
        handled
    });
    window.on_key_released(|text| with_app(|app| app.key_released(&text)));
    window.on_focus_lost(|| with_app(App::focus_lost));
    // A close request (Alt+F4, or the window manager) quits, for every
    // monitor at once, rather than closing this one window.
    window.window().on_close_requested(|| {
        with_app(App::close_requested);
        slint::CloseRequestResponse::KeepWindowShown
    });
}

/// Whether `text`, a key as Slint reports it, is a key that turns the edit
/// mode on: either Ctrl or either Meta key. On macOS, Slint reports Cmd as
/// Ctrl and Ctrl as Meta; the shortcuts take both through `control || meta`
/// (`overlay.slint`), and so does this.
fn is_edit_key(text: &str) -> bool {
    [Key::Control, Key::ControlR, Key::Meta, Key::MetaR]
        .into_iter()
        .any(|key| text == SharedString::from(key).as_str())
}

/// Whether `text`, a key as Slint reports it, is either Shift key.
fn is_shift(text: &str) -> bool {
    [Key::Shift, Key::ShiftR]
        .into_iter()
        .any(|key| text == SharedString::from(key).as_str())
}

/// Logs the details of a clipboard copy to stderr, and returns the message
/// to show on screen, if there is one.
///
/// Only a failed copy shows a message. A copy that may not last is a warning
/// on stderr alone: a clipboard manager, such as GNOME's, often keeps it, and
/// the app cannot tell, so on screen it would mostly be a false alarm.
/// `payload` picks the package that warning tells the user to install.
fn report_copy(result: Result<Copied, String>, payload: Payload) -> Option<String> {
    match result {
        Ok(Copied::Lasting) => None,
        Ok(Copied::MayNotLast) => {
            eprintln!(
                "screen-ruler: no clipboard helper for this copy, so it may not stay \
                 in the clipboard: it can go at once, or when screen-ruler quits; {}",
                clipboard::install_hint(payload)
            );
            None
        }
        Err(e) => {
            eprintln!("screen-ruler: could not copy to the clipboard: {e}");
            Some("Could not copy to the clipboard".to_string())
        }
    }
}

/// Logs why the export image could not be made, its snapshot or its crop,
/// and returns the message to show on screen.
fn report_image_failure(error: &str) -> String {
    eprintln!("screen-ruler: could not make the image: {error}");
    "Could not make the image".to_string()
}

/// The message to show if a copy keeps the app open, given the on-screen
/// message `report_copy` returned for it; `None` means the copy quits.
///
/// Every copy quits, except one that failed in a session: that stays open
/// with the message, so the annotations are not lost and the copy can be
/// retried. A failure in quick mode still quits, as there is nothing to lose.
fn stay_open_message(failure: Option<String>, session: bool) -> Option<String> {
    failure.filter(|_| session)
}

/// Updates `model` to `rows`, touching only the rows that changed.
fn sync<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    if model.row_count() != rows.len() {
        model.set_vec(rows);
        return;
    }
    for (index, row) in rows.into_iter().enumerate() {
        if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
}

/// The shortcut help for `mode`, in quick or session mode.
fn help_lines(mode: Mode, session: bool) -> Vec<SharedString> {
    let click = if session {
        match mode {
            Mode::RectDrag => "Drag — place a rectangle",
            Mode::ShrinkToFit => "Drag — tighten onto the content and place it",
            Mode::Distance => "Click — place point A, then point B",
            Mode::Crosshair | Mode::Container | Mode::ColorPicker => {
                "Click — place the measurement"
            }
        }
    } else {
        match mode {
            Mode::RectDrag | Mode::ShrinkToFit => {
                "Drag — select  ·  then click or Enter — copy it, then quit"
            }
            Mode::Distance => "Click — place point A, then point B to copy, then quit",
            Mode::Crosshair | Mode::Container | Mode::ColorPicker => {
                "Click — copy the measurement, then quit"
            }
        }
    };
    let guide = if session {
        "G — place a guide across the screen  ·  G again turns it  ·  Esc cancels"
    } else {
        "G — place a guide across the screen, in session mode"
    };
    let (copy, undo_or_session, leave) = if session {
        (
            "Ctrl+C — copy all annotations as Markdown, then quit",
            "Ctrl+Z or Z — undo  ·  Ctrl+Shift+Z — redo",
            "Tab or Esc — leave session mode  ·  Q — quit",
        )
    } else {
        (
            "Ctrl+C — copy the measurement, then quit",
            "Tab — session mode: place several annotations",
            "Esc or Q — quit",
        )
    };
    let mut lines: Vec<SharedString> = vec![
        format!("1–{MODE_COUNT} — switch measurement mode").into(),
        click.into(),
        copy.into(),
    ];
    if session {
        lines.push(
            "Ctrl+Shift+C — drag a region or click a screen to copy it as an image, then quit  ·  \
             Esc cancels"
                .into(),
        );
    }
    lines.push(guide.into());
    if session {
        lines.push("Hold Shift — measure to guides only, ignoring detected edges".into());
        lines.push(
            "Hold Ctrl — show the handles  ·  drag one, or a guide, to move it, Esc puts it back"
                .into(),
        );
        lines.push(
            "Right-click — remove an annotation  ·  hold Ctrl to see which, Ctrl+Z puts it back"
                .into(),
        );
    }
    lines.extend([
        undo_or_session.into(),
        "Wheel — adjust the first slider: the snap distance while placing a guide".into(),
        "? or H — toggle this help (hover it to hide it)".into(),
        leave.into(),
    ]);
    lines
}

/// The placed annotations on `monitor`, as its window draws them, in the
/// order they were placed. A guide's label that would overlap the label of a
/// guide placed before it, of either orientation, is left out, so that the
/// labels stay readable: the guide still shows, and the Markdown still
/// lists it. A label left out, or not shown at all, hides no other. Undo and
/// redo change which labels show, as they change the order.
///
/// `screen`, `region` and `font` are as for [`annotation_mark`], so the
/// rule holds in an image export too, where labels move into the region.
/// `edit` says which annotations show their handles, and which one is
/// highlighted, its hot part's handle filled.
fn placed_marks(
    annotations: &[Annotation],
    monitor: usize,
    screen: Rect,
    region: Option<Rect>,
    font: ChipFont,
    edit: EditMarks,
) -> Vec<AnnotationMark> {
    let mut shown_labels: Vec<Rect> = Vec::new();
    annotations
        .iter()
        .enumerate()
        .filter(|(_, a)| a.at.monitor == monitor)
        .map(|(index, annotation)| {
            let mut mark = annotation_mark(annotation, screen, region, font);
            // A guide's highlight band is its handle.
            mark.handles = edit.handles_on == Some(monitor) && mark.kind != MarkKind::Guide;
            if let Some((_, grip)) = edit.hot.filter(|(hot, _)| *hot == index) {
                mark.highlighted = true;
                mark.hot_handle = handle(grip);
            }
            if mark.kind == MarkKind::Guide && !mark.text.is_empty() {
                // The label as `GuideLine` draws it.
                let label = Rect {
                    monitor,
                    x: mark.chip_x,
                    y: mark.chip_y,
                    width: mark.width,
                    height: font.height,
                };
                if shown_labels
                    .iter()
                    .any(|&other| overlap(label, other).is_some())
                {
                    // `GuideLine` shows no label for an empty text.
                    mark.text = SharedString::new();
                } else {
                    shown_labels.push(label);
                }
            }
            mark
        })
        .collect()
}

/// Where a guide's label showing `text` is drawn, in its window's logical
/// px: [`GUIDE_LABEL_OFFSET`] past its anchor, flipped to the anchor's other
/// side when it would go past the frame, then kept the chip margin inside
/// it. `None` when the label, with its margins, is too big for the frame: in
/// an export region too small to hold it, it would cover the content and be
/// cut off in the image, so the image leaves it out. The window always holds
/// it.
///
/// The only placement of guide labels: `GuideLine` (`overlay.slint`) draws
/// the chip at this corner and width as they are.
fn guide_label_rect(label: GuideLabel, text: &str, font: ChipFont) -> Option<Rect> {
    let GuideLabel { anchor, frame } = label;
    let (width, height) = (font.width(text), font.height);
    let fits =
        width + 2.0 * font.margin <= frame.width && height + 2.0 * font.margin <= frame.height;
    if !fits {
        return None;
    }
    let x = chip_axis(anchor.0 - frame.x, width, frame.width, font.margin);
    let y = chip_axis(anchor.1 - frame.y, height, frame.height, font.margin);
    Some(Rect {
        x: frame.x + x,
        y: frame.y + y,
        width,
        height,
        ..frame
    })
}

/// One axis of [`guide_label_rect`], in a frame starting at 0 and `frame`
/// long: [`GUIDE_LABEL_OFFSET`] past its `anchor`, flipped to the anchor's
/// other side when it would go past the frame, then kept `margin` inside.
fn chip_axis(anchor: f32, length: f32, frame: f32, margin: f32) -> f32 {
    let desired = anchor + GUIDE_LABEL_OFFSET;
    let flipped = if desired + length + margin > frame {
        anchor - GUIDE_LABEL_OFFSET - length
    } else {
        desired
    };
    flipped.min(frame - length - margin).max(margin)
}

/// A placed annotation as its window draws it: the same marks and chip
/// as the live measurement it was placed from. `screen` is the whole window
/// and `region` the image export's region on it, if any, both in its logical
/// px, and `font` the chip font: they place a guide's label (see
/// [`guide_label`] and [`guide_label_rect`]), whose text is left empty when
/// it does not fit.
fn annotation_mark(
    annotation: &Annotation,
    screen: Rect,
    region: Option<Rect>,
    font: ChipFont,
) -> AnnotationMark {
    let (x, y) = (annotation.at.x, annotation.at.y);
    let mut mark = AnnotationMark {
        x,
        y,
        chip_x: x,
        chip_y: y,
        chip_offset_x: CHIP_OFFSET.0,
        chip_offset_y: CHIP_OFFSET.1,
        ..AnnotationMark::default()
    };
    match &annotation.kind {
        AnnotationKind::Crosshair {
            north,
            south,
            west,
            east,
            ..
        } => {
            mark.kind = MarkKind::Crosshair;
            mark.text = annotation.measurement_text().into();
            mark.rays = Rays {
                north: y - north,
                south: south - y,
                west: x - west,
                east: east - x,
            };
        }
        AnnotationKind::Rect { width, height, .. } => {
            mark.kind = MarkKind::Rect;
            mark.text = annotation.measurement_text().into();
            mark.width = *width;
            mark.height = *height;
        }
        AnnotationKind::Color { sample, radius } => {
            mark.kind = MarkKind::Color;
            mark.text = notations(sample);
            mark.radius = *radius;
            mark.swatch = swatch(sample);
        }
        AnnotationKind::Distance { to_x, to_y, .. } => {
            let distance = DistanceMark::between((x, y), (*to_x, *to_y));
            mark.kind = MarkKind::Distance;
            mark.text = annotation.measurement_text().into();
            mark.bx = *to_x;
            mark.by = *to_y;
            mark.legs = distance.legs;
            (mark.dx, mark.dy) = distance.leg_texts();
            (mark.chip_x, mark.chip_y) = distance.mid;
            (mark.chip_offset_x, mark.chip_offset_y) = distance.chip_offset;
        }
        AnnotationKind::Guide { orientation } => {
            mark.kind = MarkKind::Guide;
            mark.vertical = *orientation == Orientation::Vertical;
            let text = annotation.measurement_text();
            let label = guide_label(annotation.at, *orientation, screen, region);
            // Left without text, `GuideLine` shows no label.
            if let Some(chip) = guide_label_rect(label, &text, font) {
                mark.text = text.into();
                (mark.chip_x, mark.chip_y, mark.width) = (chip.x, chip.y, chip.width);
            }
        }
    }
    mark
}

/// The Guide button's tooltip: what a click on it does now, which is what G
/// does.
fn guide_tooltip(guide: Option<GuidePlacement>) -> &'static str {
    match guide.map(|guide| guide.orientation) {
        None => "Guide: place a line across the screen  (G)",
        Some(Orientation::Vertical) => "Turn the guide horizontal  (G)",
        Some(Orientation::Horizontal) => "Turn the guide vertical  (G)",
    }
}

/// Where a placed guide's label goes: its anchor, and the frame the label
/// is kept inside, in its window's logical px.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GuideLabel {
    anchor: (f32, f32),
    frame: Rect,
}

/// A guide's label sits at the far end of the guide within its frame: the
/// bottom of a vertical guide and the right end of a horizontal one, away
/// from the controls along the top.
///
/// The frame is the whole window, `screen`, unless the image export's
/// `region` on that window crosses the guide: it is then the part of the
/// region on the window, so that the label is in the image. A region under a
/// pixel on a side is a click, which exports the whole screen, so it changes
/// nothing. Where the label then lands, if it fits, is
/// [`guide_label_rect`]'s; a label that would overlap an earlier guide's is
/// left out ([`placed_marks`]).
fn guide_label(
    at: Point,
    orientation: Orientation,
    screen: Rect,
    region: Option<Rect>,
) -> GuideLabel {
    let position = orientation.position(at);
    let crosses = |frame: &Rect| match orientation {
        Orientation::Vertical => frame.x <= position && position < frame.x + frame.width,
        Orientation::Horizontal => frame.y <= position && position < frame.y + frame.height,
    };
    let frame = export_part(screen, region)
        .filter(crosses)
        .unwrap_or(screen);
    let anchor = match orientation {
        Orientation::Vertical => (position, frame.y + frame.height),
        Orientation::Horizontal => (frame.x + frame.width, position),
    };
    GuideLabel { anchor, frame }
}

/// The part of the image export's `region` on the window, `screen`, while a
/// region is dragged. A region under a pixel on a side is a click, which
/// exports the whole screen, so it has no part.
fn export_part(screen: Rect, region: Option<Rect>) -> Option<Rect> {
    region
        .and_then(|region| overlap(region, screen))
        .filter(|part| part.width >= 1.0 && part.height >= 1.0)
}

// ------------------------------------------------------------- brackets

/// How far a guide's label sits from its guide and from the frame's far
/// edge ([`guide_label_rect`]), which the brackets clear the labels by.
const GUIDE_LABEL_OFFSET: f32 = 6.0;

/// Room a bracket's chip keeps from what it must not touch: the guides, the
/// guide labels and the other chips.
const BRACKET_GAP: f32 = 6.0;

/// The chip font, as Slint measures it (`chip-advance` and the other probes
/// in `overlay.slint`). Chips are monospace, so the guide labels and the
/// brackets can be laid out here, where all of them are known at once.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ChipFont {
    /// The width of one character.
    advance: f32,
    /// A chip's width beyond its text.
    padding: f32,
    height: f32,
    /// Kept between a chip and the edges of what it is drawn in.
    margin: f32,
}

impl ChipFont {
    /// What `window` measures.
    fn of(window: &Overlay) -> ChipFont {
        ChipFont {
            advance: window.get_chip_advance(),
            padding: window.get_chip_padding(),
            height: window.get_chip_height(),
            margin: window.get_chip_margin(),
        }
    }

    /// The width of a chip showing `text`.
    fn width(&self, text: &str) -> f32 {
        text.chars().count() as f32 * self.advance + self.padding
    }
}

/// Whether the bracket of `pair` shows in the window. Outside an image
/// export it always does. In a dragged export, whose part on the window is
/// `part`, it does only when both its guides are in that part, so that the
/// image never holds a distance to a guide it does not show.
fn shows_bracket(pair: &GuidePair, part: Option<Rect>) -> bool {
    let Some(part) = part else {
        return true;
    };
    let (start, length) = match pair.orientation {
        Orientation::Vertical => (part.x, part.width),
        Orientation::Horizontal => (part.y, part.height),
    };
    start <= pair.from && pair.to < start + length
}

/// Where a bracket is drawn, in its window's logical px.
#[derive(Clone, Copy, Debug, PartialEq)]
struct BracketPlace {
    /// The line's own coordinate: a y between vertical guides, an x between
    /// horizontal ones.
    line: f32,
    /// The chip's top-left corner.
    chip: (f32, f32),
    chip_width: f32,
}

/// One bracket's chip, while [`lay_out_brackets`] places it: along the
/// guides' axis (x between vertical guides, y between horizontal ones) and
/// across it.
struct BracketChip {
    /// Where the chip starts along the axis, and its length there.
    start: f32,
    length: f32,
    /// Its thickness across the axis.
    thickness: f32,
    /// What the bracket covers along the axis: its line and its chip.
    hull: (f32, f32),
}

/// Lays out the brackets of `pairs`, all on one window, inside `frame`, the
/// window or the image export's part of it. `guides` are the window's, whose
/// labels the brackets clear. Returns where each pair's bracket goes, or
/// `None` for one that does not fit the frame.
///
/// The rule, for the vertical pairs and the horizontal ones apart:
/// - A chip sits in the middle of its line when it fits between the two
///   guides. Otherwise it goes just past the second guide, or, with no room
///   there, just before the first.
/// - The brackets go in rows near the frame's far edge (the bottom for
///   vertical guides, the right for horizontal ones), the first row just
///   clear of the guides' labels there, the next ones further in. Each goes
///   in the first row where it overlaps nothing, its line and chip taken
///   together, so no two chips overlap.
/// - A bracket whose row or chip does not fit the frame is not shown.
fn lay_out_brackets(
    pairs: &[GuidePair],
    guides: &[Guide],
    frame: Rect,
    font: ChipFont,
) -> Vec<Option<BracketPlace>> {
    let mut places = vec![None; pairs.len()];
    for orientation in [Orientation::Vertical, Orientation::Horizontal] {
        let vertical = orientation == Orientation::Vertical;
        // The frame along the axis, and across it from its far edge.
        let (along_start, along_end, far, depth) = if vertical {
            let bottom = frame.y + frame.height;
            (frame.x, frame.x + frame.width, bottom, frame.height)
        } else {
            let right = frame.x + frame.width;
            (frame.y, frame.y + frame.height, right, frame.width)
        };
        // How deep the guides' labels reach in from the far edge.
        let labels = if vertical {
            font.height
        } else {
            guides
                .iter()
                .filter(|g| g.orientation == orientation)
                .map(|g| font.width(&format_guide(orientation, g.position)))
                .fold(0.0, f32::max)
        };

        let mut chips: Vec<(usize, BracketChip)> = pairs
            .iter()
            .enumerate()
            .filter(|(_, pair)| pair.orientation == orientation)
            .filter_map(|(index, pair)| {
                let width = font.width(&format_distance(pair.distance()));
                let (length, thickness) = if vertical {
                    (width, font.height)
                } else {
                    (font.height, width)
                };
                let (from, to) = (pair.from, pair.to);
                let room = (along_start + font.margin, along_end - font.margin);
                let start = chip_start((from, to), length, room)?;
                let hull = (from.min(start), to.max(start + length));
                Some((
                    index,
                    BracketChip {
                        start,
                        length,
                        thickness,
                        hull,
                    },
                ))
            })
            .collect();

        chips.sort_by(|a, b| a.1.hull.0.total_cmp(&b.1.hull.0));
        let hulls: Vec<(f32, f32)> = chips.iter().map(|(_, chip)| chip.hull).collect();
        let row_of = first_fit_rows(&hulls);
        // Each row is as thick as its thickest chip, and starts that much
        // further in than the one before it, past the gap.
        let mut thicknesses = vec![0.0_f32; row_of.iter().max().map_or(0, |row| row + 1)];
        for ((_, chip), &row) in chips.iter().zip(&row_of) {
            thicknesses[row] = thicknesses[row].max(chip.thickness);
        }
        let mut inset = GUIDE_LABEL_OFFSET + labels + BRACKET_GAP;
        let mut insets = Vec::with_capacity(thicknesses.len());
        for thickness in &thicknesses {
            insets.push(inset);
            inset += thickness + BRACKET_GAP;
        }

        for ((index, chip), row) in chips.iter().zip(row_of) {
            let (inset, thickness) = (insets[row], thicknesses[row]);
            if inset + thickness + font.margin > depth {
                continue;
            }
            let line = far - inset - thickness / 2.0;
            let across = line - chip.thickness / 2.0;
            places[*index] = Some(BracketPlace {
                line,
                chip: if vertical {
                    (chip.start, across)
                } else {
                    (across, chip.start)
                },
                chip_width: if vertical {
                    chip.length
                } else {
                    chip.thickness
                },
            });
        }
    }
    places
}

/// Where a bracket's chip, `length` long along the axis, starts between
/// guides at `from` and `to`, kept inside `room`: in the middle when it fits
/// between them, else just past the second guide, else just before the
/// first. With room on neither side, in the middle again, moved into the
/// room. `None` when the chip is longer than the room.
fn chip_start((from, to): (f32, f32), length: f32, room: (f32, f32)) -> Option<f32> {
    let middle = (from + to - length) / 2.0;
    if length + 2.0 * BRACKET_GAP <= to - from {
        Some(middle)
    } else if to + BRACKET_GAP + length <= room.1 {
        Some(to + BRACKET_GAP)
    } else if from - BRACKET_GAP - length >= room.0 {
        Some(from - BRACKET_GAP - length)
    } else if length <= room.1 - room.0 {
        Some(middle.clamp(room.0, room.1 - length))
    } else {
        None
    }
}

/// The row of each bracket covering `hulls` along the axis, given in order
/// of their start: the first row where it overlaps no bracket already
/// there. Brackets that only touch, as two sharing a guide do, share a row.
fn first_fit_rows(hulls: &[(f32, f32)]) -> Vec<usize> {
    // Where each row's last bracket ends.
    let mut ends: Vec<f32> = Vec::new();
    hulls
        .iter()
        .map(|&(start, end)| {
            let row = ends
                .iter()
                .position(|&row_end| row_end <= start)
                .unwrap_or_else(|| {
                    ends.push(f32::NEG_INFINITY);
                    ends.len() - 1
                });
            ends[row] = end;
            row
        })
        .collect()
}

/// The bracket of `pair` as its window draws it, at `place`.
fn bracket_mark(pair: &GuidePair, place: BracketPlace) -> AnnotationMark {
    let vertical = pair.orientation == Orientation::Vertical;
    let mut mark = AnnotationMark {
        kind: MarkKind::Bracket,
        vertical,
        text: format_distance(pair.distance()).into(),
        chip_x: place.chip.0,
        chip_y: place.chip.1,
        width: place.chip_width,
        ..AnnotationMark::default()
    };
    if vertical {
        (mark.x, mark.bx, mark.y) = (pair.from, pair.to, place.line);
    } else {
        (mark.y, mark.by, mark.x) = (pair.from, pair.to, place.line);
    }
    mark
}

/// The part of `a` inside `b`, two rects on one window, or `None` when they
/// do not overlap.
fn overlap(a: Rect, b: Rect) -> Option<Rect> {
    let (left, top) = (a.x.max(b.x), a.y.max(b.y));
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    (right > left && bottom > top).then_some(Rect {
        monitor: a.monitor,
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

/// The colour of `sample`, for its swatch.
fn swatch(sample: &Sample) -> slint::Color {
    slint::Color::from_rgb_u8(sample.r, sample.g, sample.b)
}

/// The notations of `sample` (hex, rgb() and hsl()), one per line, as the
/// colour bubble stacks them, live or placed.
fn notations(sample: &Sample) -> SharedString {
    sample.notations().join("\n").into()
}

/// The live marks one window shows, in its logical px.
struct Live {
    crosshair: Option<(f32, f32, LogicalRays)>,
    guide: Option<GuidePreview>,
    rect: Option<Rect>,
    /// Whether the placement marker below is pulled onto an edge.
    snapped: bool,
    snap: Option<(f32, f32)>,
    color: Option<ColorMark>,
    distance: Option<DistanceMark>,
    /// Text and the point it is anchored to.
    chip: Option<(String, f32, f32)>,
    /// Where the chip sits relative to its anchor.
    chip_offset: (f32, f32),
    hint: Option<&'static str>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            crosshair: None,
            guide: None,
            rect: None,
            snapped: false,
            snap: None,
            color: None,
            distance: None,
            chip: None,
            chip_offset: CHIP_OFFSET,
            hint: None,
        }
    }
}

/// The bottom hint while Shift is held in a mode it changes.
const GUIDES_ONLY_HINT: &str = "Shift held: measuring to guides only, detected edges ignored";

/// The bottom hint in the edit mode, while Ctrl is held.
const EDIT_HINT: &str = "Ctrl held: drag a handle or a guide to move it · right-click removes";

/// The bottom hint while an annotation is moved, when Shift changes nothing
/// it measures.
const MOVE_HINT: &str = "Release to drop it · Esc puts it back";

/// The bottom hint while `moving` is moved and the move measures to
/// `measured_to`: [`GUIDES_ONLY_HINT`] while Shift is held, on what Shift
/// changes, a rectangle, a distance or a crosshair, as when they are placed;
/// [`MOVE_HINT`] otherwise. A guide snaps onto edges and a colour sample
/// measures to nothing, with or without Shift.
fn move_hint(moving: &Moving, measured_to: MeasuredTo) -> &'static str {
    let shift_counts = matches!(
        moving.before.kind,
        AnnotationKind::Rect { .. }
            | AnnotationKind::Distance { .. }
            | AnnotationKind::Crosshair { .. }
    );
    if shift_counts && measured_to == MeasuredTo::GuidesOnly {
        GUIDES_ONLY_HINT
    } else {
        MOVE_HINT
    }
}

/// The chip's usual place: just below and right of its anchor.
const CHIP_OFFSET: (f32, f32) = (14.0, 4.0);

/// The guide being placed, as its preview line shows it.
struct GuidePreview {
    orientation: Orientation,
    /// Its x when vertical, its y when horizontal.
    position: f32,
    /// Whether it was pulled onto an edge.
    snapped: bool,
}

struct ColorMark {
    x: f32,
    y: f32,
    radius: f32,
    swatch: slint::Color,
    /// Hex, rgb() and hsl(), one per line.
    text: SharedString,
}

/// A distance being measured from A to B.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DistanceMark {
    a: (f32, f32),
    b: (f32, f32),
    delta: (f32, f32),
    mid: (f32, f32),
    /// Whether the line is diagonal enough to show its dashed legs.
    legs: bool,
    /// Offsets the total chip off the line, along its normal, so it never
    /// sits on top of what it measures.
    chip_offset: (f32, f32),
}

impl DistanceMark {
    const CHIP_CLEARANCE: f32 = 14.0;

    fn between(a: (f32, f32), b: (f32, f32)) -> Self {
        let delta = (b.0 - a.0, b.1 - a.1);
        let length = (delta.0 * delta.0 + delta.1 * delta.1).sqrt();
        let chip_offset = if length > 0.0 {
            let normal = (-delta.1 / length, delta.0 / length);
            (
                normal.0 * Self::CHIP_CLEARANCE,
                normal.1 * Self::CHIP_CLEARANCE,
            )
        } else {
            CHIP_OFFSET
        };
        Self {
            a,
            b,
            delta,
            mid: ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
            legs: shows_delta_breakdown(delta.0, delta.1),
            chip_offset,
        }
    }

    /// The lengths of the horizontal and vertical legs, as their chips show
    /// them.
    fn leg_texts(&self) -> (SharedString, SharedString) {
        (
            format_distance(self.delta.0.abs()).into(),
            format_distance(self.delta.1.abs()).into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{names_key, KEYS};

    fn at(x: f32, y: f32) -> Point {
        Point { monitor: 0, x, y }
    }

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect {
            monitor: 0,
            x,
            y,
            width,
            height,
        }
    }

    /// A 1920 × 1080 window.
    const SCREEN: Rect = Rect {
        monitor: 0,
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };

    #[test]
    fn a_placed_crosshair_draws_the_rays_it_was_measured_with() {
        // Stored as ray endpoints, drawn as lengths from the cursor.
        let annotation = Annotation {
            at: at(100.0, 50.0),
            kind: AnnotationKind::Crosshair {
                north: 30.0,
                south: 80.0,
                west: 60.0,
                east: 150.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        };
        let mark = annotation_mark(&annotation, SCREEN, None, FONT);
        assert_eq!(mark.kind, MarkKind::Crosshair);
        assert_eq!((mark.rays.north, mark.rays.south), (20.0, 30.0));
        assert_eq!((mark.rays.west, mark.rays.east), (40.0, 50.0));
        assert_eq!(mark.text, "90 \u{00D7} 50 px");
        assert_eq!((mark.chip_x, mark.chip_y), (100.0, 50.0));
    }

    #[test]
    fn a_placed_distance_puts_its_chip_off_the_middle_of_the_line() {
        let annotation = Annotation {
            at: at(0.0, 0.0),
            kind: AnnotationKind::Distance {
                to_x: 100.0,
                to_y: 0.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        };
        let mark = annotation_mark(&annotation, SCREEN, None, FONT);
        assert_eq!(mark.kind, MarkKind::Distance);
        assert_eq!((mark.bx, mark.by), (100.0, 0.0));
        assert_eq!((mark.chip_x, mark.chip_y), (50.0, 0.0));
        assert_eq!((mark.chip_offset_x, mark.chip_offset_y), (0.0, 14.0));
        assert!(!mark.legs);
    }

    #[test]
    fn a_placed_diagonal_distance_labels_both_legs() {
        let annotation = Annotation {
            at: at(0.0, 0.0),
            kind: AnnotationKind::Distance {
                to_x: 100.0,
                to_y: 50.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        };
        let mark = annotation_mark(&annotation, SCREEN, None, FONT);
        assert!(mark.legs);
        assert_eq!((mark.dx.as_str(), mark.dy.as_str()), ("100 px", "50 px"));
    }

    #[test]
    fn leg_texts_are_lengths_whatever_the_direction() {
        // B up and to the left of A: negative deltas, positive lengths.
        let mark = DistanceMark::between((100.0, 50.0), (0.0, 0.0));
        let (dx, dy) = mark.leg_texts();
        assert_eq!((dx.as_str(), dy.as_str()), ("100 px", "50 px"));
    }

    #[test]
    fn a_placed_rectangle_draws_its_size_from_its_corner() {
        let annotation = Annotation {
            at: at(10.0, 20.0),
            kind: AnnotationKind::Rect {
                width: 100.0,
                height: 50.0,
                mode: Mode::RectDrag,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        };
        let mark = annotation_mark(&annotation, SCREEN, None, FONT);
        assert_eq!(mark.kind, MarkKind::Rect);
        assert_eq!((mark.x, mark.y), (10.0, 20.0));
        assert_eq!((mark.width, mark.height), (100.0, 50.0));
        assert_eq!(mark.text, "100 \u{00D7} 50 px");
        assert_eq!((mark.chip_x, mark.chip_y), (10.0, 20.0));
    }

    #[test]
    fn a_placed_colour_shows_every_notation_in_its_bubble() {
        let sample = Sample::from_rgb(255, 0, 0);
        let annotation = Annotation {
            at: at(5.0, 6.0),
            kind: AnnotationKind::Color {
                sample: sample.clone(),
                radius: 3.0,
            },
        };
        let mark = annotation_mark(&annotation, SCREEN, None, FONT);
        assert_eq!(mark.kind, MarkKind::Color);
        assert_eq!(mark.radius, 3.0);
        assert_eq!(mark.text, sample.notations().join("\n"));
    }

    #[test]
    fn a_placed_colour_swatch_is_the_opaque_sampled_colour() {
        let annotation = Annotation {
            at: at(5.0, 6.0),
            kind: AnnotationKind::Color {
                sample: Sample::from_rgb(230, 25, 94),
                radius: 0.0,
            },
        };
        let swatch = annotation_mark(&annotation, SCREEN, None, FONT).swatch;
        // The default colour is transparent: an unset swatch would vanish.
        assert_eq!(
            (swatch.red(), swatch.green(), swatch.blue(), swatch.alpha()),
            (230, 25, 94, 255)
        );
    }

    #[test]
    fn colour_notations_stack_hex_rgb_then_hsl() {
        let text = notations(&Sample::from_rgb(230, 25, 94));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert_eq!(lines[0], "#E6195E");
        assert_eq!(lines[1], "rgb(230, 25, 94)");
        assert!(lines[2].starts_with("hsl("), "{text}");
    }

    #[test]
    fn a_lasting_copy_needs_no_message() {
        assert_eq!(report_copy(Ok(Copied::Lasting), Payload::Text), None);
    }

    #[test]
    fn a_copy_that_may_not_last_shows_no_message() {
        assert_eq!(report_copy(Ok(Copied::MayNotLast), Payload::Text), None);
    }

    #[test]
    fn a_failed_copy_says_so() {
        assert_eq!(
            report_copy(Err("no display".to_string()), Payload::Text).as_deref(),
            Some("Could not copy to the clipboard")
        );
    }

    #[test]
    fn an_image_that_could_not_be_made_says_so() {
        assert_eq!(
            report_image_failure("no snapshot"),
            "Could not make the image"
        );
    }

    #[test]
    fn a_failed_session_copy_stays_open_with_its_message() {
        let failure = report_copy(Err("no display".to_string()), Payload::Text);
        assert_eq!(
            stay_open_message(failure, true).as_deref(),
            Some("Could not copy to the clipboard")
        );
    }

    #[test]
    fn a_session_copy_that_may_not_last_still_quits() {
        let failure = report_copy(Ok(Copied::MayNotLast), Payload::Text);
        assert_eq!(stay_open_message(failure, true), None);
    }

    #[test]
    fn a_failed_quick_copy_quits() {
        let failure = report_copy(Err("no display".to_string()), Payload::Text);
        assert_eq!(stay_open_message(failure, false), None);
    }

    #[test]
    fn a_successful_copy_quits() {
        for session in [false, true] {
            let failure = report_copy(Ok(Copied::Lasting), Payload::Text);
            assert_eq!(
                stay_open_message(failure, session),
                None,
                "session: {session}"
            );
        }
    }

    #[test]
    fn the_help_says_what_a_click_does_in_each_mode() {
        let quick = help_lines(Mode::Crosshair, false);
        assert!(quick.iter().any(|l| l.contains("then quit")));
        assert!(quick.iter().any(|l| l.starts_with("Tab")), "{quick:?}");

        for mode in Mode::ALL {
            let session = help_lines(mode, true);
            let click = session
                .iter()
                .find(|l| l.starts_with("Click") || l.starts_with("Drag"))
                .expect("a click line");
            assert!(
                !click.contains("then quit"),
                "{mode:?}: nothing quits on a click in a session: {session:?}"
            );
            assert!(session.iter().any(|l| l.contains("undo")), "{mode:?}");
        }
    }

    #[test]
    fn the_session_help_says_a_copy_quits() {
        let session = help_lines(Mode::Crosshair, true);
        assert!(
            session
                .iter()
                .any(|l| l.starts_with("Ctrl+C") && l.ends_with("then quit")),
            "{session:?}"
        );
    }

    #[test]
    fn the_session_help_names_the_undo_and_leave_keys() {
        let session = help_lines(Mode::Crosshair, true);
        assert!(
            session.iter().any(|l| l.starts_with("Ctrl+Z or Z")),
            "{session:?}"
        );
        assert!(
            session.iter().any(|l| l.starts_with("Tab or Esc")),
            "{session:?}"
        );
    }

    #[test]
    fn the_session_help_names_the_image_export_key() {
        let session = help_lines(Mode::Crosshair, true);
        assert!(
            session.iter().any(|l| l.starts_with("Ctrl+Shift+C")
                && l.contains("then quit")
                && l.ends_with("Esc cancels")),
            "{session:?}"
        );
    }

    #[test]
    fn the_quick_help_does_not_offer_the_image_export() {
        let quick = help_lines(Mode::Crosshair, false);
        assert!(
            !quick.iter().any(|l| l.contains("Ctrl+Shift+C")),
            "{quick:?}"
        );
    }

    #[test]
    fn the_shortcut_help_names_every_bound_key() {
        let help = Mode::ALL
            .iter()
            .flat_map(|&mode| [help_lines(mode, false), help_lines(mode, true)])
            .flatten()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        for key in KEYS {
            assert!(names_key(&help, key), "missing {key:?}:\n{help}");
        }
        assert!(help.contains(&format!("1–{MODE_COUNT}")), "{help}");
    }

    #[test]
    fn the_quick_help_names_the_quit_keys() {
        let quick = help_lines(Mode::Crosshair, false);
        assert!(quick.iter().any(|l| l.starts_with("Esc or Q")), "{quick:?}");
    }

    /// A session placing a guide, in `mode`.
    fn placing_guide(mode: Mode) -> RulerState {
        let mut state = RulerState::new(85.0, false);
        state.set_session(true);
        state.set_mode(mode);
        state.start_or_turn_guide();
        state
    }

    #[test]
    fn while_a_guide_is_placed_a_press_acts_on_the_guide_in_every_mode() {
        for mode in Mode::ALL {
            let state = placing_guide(mode);
            assert_eq!(
                press_target(&state, false, at(10.0, 10.0)),
                PressTarget::Guide,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn once_the_guide_is_placed_a_press_acts_on_the_mode_again() {
        let mut state = placing_guide(Mode::RectDrag);
        state.pointer = Some(at(10.0, 10.0));
        state.guide.as_mut().unwrap().at = state.pointer;
        state.place_guide(0);
        assert_eq!(
            press_target(&state, false, at(10.0, 10.0)),
            PressTarget::Drag
        );
    }

    /// `state` with every step Esc can take after cancelling the guide, all
    /// pending at once.
    fn with_every_other_escape_step(mut state: RulerState) -> RulerState {
        state.export_armed = true;
        state.drag.active = true;
        state.drag.has_selection = true;
        state.distance_anchor = Some(at(1.0, 2.0));
        state
    }

    #[test]
    fn esc_cancels_the_guide_placement_before_any_other_step() {
        let state = with_every_other_escape_step(placing_guide(Mode::Distance));
        assert_eq!(escape_step(&state), EscapeStep::CancelGuide);
    }

    #[test]
    fn with_no_guide_being_placed_esc_cancels_the_export_first() {
        let mut state = with_every_other_escape_step(placing_guide(Mode::Distance));
        state.cancel_guide();
        assert_eq!(escape_step(&state), EscapeStep::CancelExport);
    }

    #[test]
    fn a_placed_guide_draws_across_the_window_with_its_position() {
        let vertical = Annotation {
            at: at(412.0, 80.0),
            kind: AnnotationKind::Guide {
                orientation: Orientation::Vertical,
            },
        };
        let mark = annotation_mark(&vertical, SCREEN, None, FONT);
        assert_eq!(mark.kind, MarkKind::Guide);
        assert!(mark.vertical);
        assert_eq!(mark.x, 412.0);
        assert_eq!(mark.text, "x = 412");

        let horizontal = Annotation {
            at: at(12.0, 230.5),
            kind: AnnotationKind::Guide {
                orientation: Orientation::Horizontal,
            },
        };
        let mark = annotation_mark(&horizontal, SCREEN, None, FONT);
        assert!(!mark.vertical);
        assert_eq!(mark.y, 230.5);
        assert_eq!(mark.text, "y = 230.5");
    }

    #[test]
    fn with_no_export_region_a_vertical_guide_label_sits_at_the_bottom_of_the_screen() {
        let label = guide_label(at(412.0, 80.0), Orientation::Vertical, SCREEN, None);
        assert_eq!(label.anchor, (412.0, 1080.0));
        assert_eq!(label.frame, SCREEN);
    }

    #[test]
    fn with_no_export_region_a_horizontal_guide_label_sits_at_the_right_of_the_screen() {
        let label = guide_label(at(12.0, 230.5), Orientation::Horizontal, SCREEN, None);
        assert_eq!(label.anchor, (1920.0, 230.5));
        assert_eq!(label.frame, SCREEN);
    }

    #[test]
    fn a_vertical_guide_crossing_the_export_region_labels_the_bottom_of_the_region() {
        let region = rect(300.0, 100.0, 400.0, 200.0);
        let label = guide_label(at(412.0, 80.0), Orientation::Vertical, SCREEN, Some(region));
        assert_eq!(label.anchor, (412.0, 300.0));
        assert_eq!(label.frame, region);
    }

    #[test]
    fn a_horizontal_guide_crossing_the_export_region_labels_the_right_of_the_region() {
        let region = rect(300.0, 100.0, 400.0, 200.0);
        let label = guide_label(
            at(12.0, 230.5),
            Orientation::Horizontal,
            SCREEN,
            Some(region),
        );
        assert_eq!(label.anchor, (700.0, 230.5));
        assert_eq!(label.frame, region);
    }

    #[test]
    fn a_guide_outside_the_export_region_keeps_its_label_at_the_screen_edge() {
        let region = rect(300.0, 100.0, 400.0, 200.0);
        let label = guide_label(at(900.0, 80.0), Orientation::Vertical, SCREEN, Some(region));
        assert_eq!(label.anchor, (900.0, 1080.0));
        assert_eq!(label.frame, SCREEN);
    }

    #[test]
    fn an_export_region_running_off_the_window_keeps_the_label_on_the_window() {
        // Dragged on toward a screen to the right.
        let region = rect(1800.0, 100.0, 600.0, 200.0);
        let label = guide_label(
            at(12.0, 230.5),
            Orientation::Horizontal,
            SCREEN,
            Some(region),
        );
        assert_eq!(label.anchor, (1920.0, 230.5));
        assert_eq!(label.frame, rect(1800.0, 100.0, 120.0, 200.0));
    }

    #[test]
    fn a_click_sized_export_region_leaves_the_label_at_the_screen_edge() {
        // Under a pixel on a side, as a click that wobbled, yet crossing.
        let click = rect(411.8, 100.0, 0.5, 0.5);
        let label = guide_label(at(412.0, 80.0), Orientation::Vertical, SCREEN, Some(click));
        assert_eq!(label.frame, SCREEN);
    }

    #[test]
    fn a_placed_guide_mark_carries_its_label_corner_and_width_in_the_export_region() {
        // "x = 412" is 74 px wide: right of the guide, above the region's
        // bottom.
        let region = rect(300.0, 100.0, 400.0, 200.0);
        let guide = placed_guide(0, Orientation::Vertical, 412.0);
        let mark = annotation_mark(&guide, SCREEN, Some(region), FONT);
        assert_eq!((mark.chip_x, mark.chip_y, mark.width), (418.0, 265.0, 74.0));
    }

    #[test]
    fn the_guide_button_tooltip_says_it_places_a_guide_when_none_is_placed() {
        assert_eq!(
            guide_tooltip(None),
            "Guide: place a line across the screen  (G)"
        );
    }

    #[test]
    fn while_a_vertical_guide_is_placed_the_guide_button_tooltip_says_it_turns_it_horizontal() {
        let state = placing_guide(Mode::Crosshair);
        assert_eq!(guide_tooltip(state.guide), "Turn the guide horizontal  (G)");
    }

    #[test]
    fn while_a_horizontal_guide_is_placed_the_guide_button_tooltip_says_it_turns_it_vertical() {
        let mut state = placing_guide(Mode::Crosshair);
        state.start_or_turn_guide();
        assert_eq!(guide_tooltip(state.guide), "Turn the guide vertical  (G)");
    }

    #[test]
    fn the_help_says_how_to_place_a_guide_in_both_modes() {
        for session in [false, true] {
            let help = help_lines(Mode::Crosshair, session);
            assert!(
                help.iter().any(|l| l.starts_with("G — place a guide")),
                "{help:?}"
            );
        }
    }

    #[test]
    fn legs_show_only_for_a_meaningfully_diagonal_line() {
        assert!(!DistanceMark::between((0.0, 0.0), (100.0, 4.0)).legs);
        assert!(DistanceMark::between((0.0, 0.0), (100.0, 50.0)).legs);
    }

    #[test]
    fn the_total_chip_sits_off_the_line() {
        // A horizontal line: the chip is pushed straight down, off it.
        let mark = DistanceMark::between((0.0, 0.0), (100.0, 0.0));
        assert_eq!(mark.mid, (50.0, 0.0));
        assert_eq!(mark.chip_offset, (0.0, 14.0));
        // A zero-length line falls back to the usual offset.
        assert_eq!(
            DistanceMark::between((5.0, 5.0), (5.0, 5.0)).chip_offset,
            CHIP_OFFSET
        );
    }

    #[test]
    fn either_shift_key_is_shift() {
        assert!(is_shift(&SharedString::from(Key::Shift)));
        assert!(is_shift(&SharedString::from(Key::ShiftR)));
    }

    #[test]
    fn a_letter_typed_with_shift_is_not_shift() {
        assert!(!is_shift("S"));
        assert!(!is_shift(&SharedString::from(Key::Control)));
    }

    #[test]
    fn the_session_help_says_shift_measures_to_guides_only() {
        let session = help_lines(Mode::Crosshair, true);
        assert!(
            session.iter().any(|l| l.starts_with("Hold Shift")),
            "{session:?}"
        );
    }

    #[test]
    fn the_quick_help_does_not_offer_guides_only() {
        let quick = help_lines(Mode::Crosshair, false);
        assert!(!quick.iter().any(|l| l.contains("Hold Shift")), "{quick:?}");
    }

    // ---- the edit mode --------------------------------------------------

    #[test]
    fn either_ctrl_or_meta_key_is_the_edit_key() {
        for key in [Key::Control, Key::ControlR, Key::Meta, Key::MetaR] {
            assert!(is_edit_key(&SharedString::from(key)), "{key:?}");
        }
    }

    #[test]
    fn a_letter_typed_with_ctrl_is_not_the_edit_key() {
        assert!(!is_edit_key("z"));
        assert!(!is_edit_key("\u{1a}"), "Ctrl+Z as its control character");
        assert!(!is_edit_key(&SharedString::from(Key::Shift)));
    }

    /// A session with a guide placed, in `mode`, with Ctrl held.
    fn editing_in(mode: Mode) -> RulerState {
        let mut state = RulerState::new(85.0, false);
        state.set_session(true);
        state.set_mode(mode);
        state.add_annotation(placed_guide(0, Orientation::Vertical, 400.0));
        state.press_edit_key();
        state
    }

    #[test]
    fn in_the_edit_mode_the_live_measurement_hides_in_every_mode() {
        for mode in Mode::ALL {
            let state = editing_in(mode);
            let editing = edit_mode(&state, false, false);
            assert_eq!(live_layer(&state, editing), LiveLayer::Edit, "{mode:?}");
        }
    }

    #[test]
    fn releasing_ctrl_brings_the_live_measurement_back() {
        let mut state = editing_in(Mode::Crosshair);
        state.release_edit_key();
        let editing = edit_mode(&state, false, false);
        assert_eq!(live_layer(&state, editing), LiveLayer::Measurement);
    }

    #[test]
    fn a_left_press_in_progress_keeps_the_edit_mode_off() {
        let state = editing_in(Mode::RectDrag);
        assert!(edit_mode(&state, false, false));
        assert!(!edit_mode(&state, true, false));
    }

    #[test]
    fn a_left_press_in_the_edit_mode_off_every_annotation_targets_nothing() {
        for mode in Mode::ALL {
            let state = editing_in(mode);
            let editing = edit_mode(&state, false, false);
            assert_eq!(
                press_target(&state, editing, at(100.0, 100.0)),
                PressTarget::Nothing,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn a_left_press_in_the_edit_mode_on_a_grip_targets_a_move_in_every_mode() {
        for mode in Mode::ALL {
            // On the guide at x = 400.
            let state = editing_in(mode);
            let editing = edit_mode(&state, false, false);
            assert_eq!(
                press_target(&state, editing, at(403.0, 100.0)),
                PressTarget::Move,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn a_left_press_in_the_edit_mode_on_a_distance_connector_targets_nothing() {
        let mut state = editing_in(Mode::Crosshair);
        state.add_annotation(placed_distance((100.0, 100.0), (300.0, 100.0)));
        let editing = edit_mode(&state, false, false);
        assert_eq!(
            press_target(&state, editing, at(200.0, 102.0)),
            PressTarget::Nothing
        );
        assert_eq!(
            press_target(&state, editing, at(300.0, 102.0)),
            PressTarget::Move,
            "on its end B"
        );
    }

    #[test]
    fn a_left_press_outside_the_edit_mode_on_a_grip_places_as_usual() {
        let mut state = editing_in(Mode::Crosshair);
        state.release_edit_key();
        let editing = edit_mode(&state, false, false);
        assert_eq!(
            press_target(&state, editing, at(403.0, 100.0)),
            PressTarget::Click
        );
    }

    /// A right press at (100, 100) on monitor 0, with no left press then.
    const RIGHT_PRESS: RightPress = RightPress {
        monitor: 0,
        x: 100.0,
        y: 100.0,
        during_left_press: false,
    };

    #[test]
    fn a_right_press_and_release_without_travel_is_a_right_click() {
        assert_eq!(
            right_click(RIGHT_PRESS, (0, 102.0, 101.0), false),
            Some(at(102.0, 101.0))
        );
    }

    #[test]
    fn a_right_drag_is_not_a_right_click() {
        assert_eq!(right_click(RIGHT_PRESS, (0, 100.0, 110.0), false), None);
    }

    #[test]
    fn a_right_release_on_another_monitor_is_not_a_right_click() {
        assert_eq!(right_click(RIGHT_PRESS, (1, 100.0, 100.0), false), None);
    }

    #[test]
    fn a_right_press_made_during_a_left_press_is_not_a_right_click() {
        let press = RightPress {
            during_left_press: true,
            ..RIGHT_PRESS
        };
        assert_eq!(right_click(press, (0, 100.0, 100.0), false), None);
    }

    #[test]
    fn a_right_release_during_a_left_press_is_not_a_right_click() {
        assert_eq!(right_click(RIGHT_PRESS, (0, 100.0, 100.0), true), None);
    }

    #[test]
    fn making_the_export_image_keeps_the_edit_mode_off() {
        // Its snapshot would otherwise hold the highlight.
        let state = editing_in(Mode::Crosshair);
        assert!(!edit_mode(&state, false, true));
    }

    #[test]
    fn the_session_help_says_a_right_click_removes_an_annotation() {
        let session = help_lines(Mode::Crosshair, true);
        assert!(
            session
                .iter()
                .any(|l| l.starts_with("Right-click") && names_key(l, "Ctrl")),
            "{session:?}"
        );
    }

    #[test]
    fn the_quick_help_does_not_offer_to_remove_annotations() {
        let quick = help_lines(Mode::Crosshair, false);
        assert!(
            !quick.iter().any(|l| l.contains("Right-click")),
            "{quick:?}"
        );
    }

    // ---- brackets ------------------------------------------------------

    /// A chip font with round sizes: a chip of n characters is 8n + 18 px
    /// wide and 29 px high.
    const FONT: ChipFont = ChipFont {
        advance: 8.0,
        padding: 18.0,
        height: 29.0,
        margin: 2.0,
    };

    /// The pairs of neighbouring guides of `orientation` at `positions`, in
    /// order, on monitor 0.
    fn pairs_at(orientation: Orientation, positions: &[f32]) -> Vec<GuidePair> {
        positions
            .windows(2)
            .map(|w| GuidePair {
                monitor: 0,
                orientation,
                from: w[0],
                to: w[1],
            })
            .collect()
    }

    fn guides_at(orientation: Orientation, positions: &[f32]) -> Vec<Guide> {
        positions
            .iter()
            .map(|&position| Guide {
                monitor: 0,
                orientation,
                position,
            })
            .collect()
    }

    /// The one bracket between vertical guides at `from` and `to`, laid out
    /// in `frame`.
    fn vertical_bracket(from: f32, to: f32, frame: Rect) -> Option<BracketPlace> {
        let pairs = pairs_at(Orientation::Vertical, &[from, to]);
        let guides = guides_at(Orientation::Vertical, &[from, to]);
        lay_out_brackets(&pairs, &guides, frame, FONT)[0]
    }

    /// The chip of `place`, as a rect.
    fn chip_rect(place: BracketPlace) -> Rect {
        rect(place.chip.0, place.chip.1, place.chip_width, FONT.height)
    }

    #[test]
    fn outside_an_image_export_every_bracket_shows() {
        let pair = pairs_at(Orientation::Vertical, &[40.0, 412.0])[0];
        assert!(shows_bracket(&pair, None));
    }

    #[test]
    fn a_bracket_with_both_guides_inside_the_export_region_shows() {
        let pair = pairs_at(Orientation::Vertical, &[340.0, 412.0])[0];
        assert!(shows_bracket(&pair, Some(rect(300.0, 100.0, 400.0, 200.0))));
    }

    #[test]
    fn a_bracket_with_one_guide_outside_the_export_region_is_hidden() {
        let pair = pairs_at(Orientation::Vertical, &[40.0, 412.0])[0];
        assert!(!shows_bracket(
            &pair,
            Some(rect(300.0, 100.0, 400.0, 200.0))
        ));
    }

    #[test]
    fn a_bracket_whose_guides_are_both_outside_the_export_region_is_hidden() {
        // The gap between them crosses the region, but neither guide is in it.
        let pair = pairs_at(Orientation::Vertical, &[200.0, 800.0])[0];
        assert!(!shows_bracket(
            &pair,
            Some(rect(300.0, 100.0, 400.0, 200.0))
        ));
    }

    #[test]
    fn a_bracket_with_both_guides_inside_the_export_region_moves_into_it() {
        let region = rect(300.0, 100.0, 400.0, 200.0);
        let place = vertical_bracket(340.0, 600.0, region).expect("fits");
        let chip = chip_rect(place);
        assert!(overlap(chip, region) == Some(chip), "{chip:?}");
    }

    #[test]
    fn a_click_sized_export_region_has_no_part_of_the_window() {
        let click = rect(411.8, 100.0, 0.5, 0.5);
        assert_eq!(export_part(SCREEN, Some(click)), None);
    }

    #[test]
    fn a_chip_that_fits_between_its_guides_sits_in_the_middle_of_its_line() {
        // "372 px" is 66 px wide.
        let place = vertical_bracket(40.0, 412.0, SCREEN).expect("fits");
        assert_eq!(place.chip.0, 193.0);
        assert_eq!(place.chip.1 + FONT.height / 2.0, place.line);
    }

    #[test]
    fn the_first_row_of_brackets_clears_the_vertical_guides_labels() {
        // The labels reach 6 + 29 px up from the bottom; then the gap.
        let place = vertical_bracket(40.0, 412.0, SCREEN).expect("fits");
        assert_eq!(place.chip.1 + FONT.height, 1080.0 - 6.0 - 29.0 - 6.0);
    }

    #[test]
    fn the_first_row_of_brackets_clears_the_widest_horizontal_guide_label() {
        // "y = 1000.5" is 98 px wide, the widest of the three labels. Both
        // chips share a row, the widest of them reaching its edge.
        let positions = [0.0, 52.0, 1000.5];
        let pairs = pairs_at(Orientation::Horizontal, &positions);
        let guides = guides_at(Orientation::Horizontal, &positions);
        let rights: Vec<f32> = lay_out_brackets(&pairs, &guides, SCREEN, FONT)
            .iter()
            .map(|place| place.map(|p| p.chip.0 + p.chip_width).expect("fits"))
            .collect();
        let edge = 1920.0 - 6.0 - 98.0 - 6.0;
        assert!(rights.iter().all(|&right| right <= edge), "{rights:?}");
        assert_eq!(rights.iter().copied().fold(0.0, f32::max), edge);
    }

    #[test]
    fn a_chip_too_wide_for_its_gap_goes_just_past_the_second_guide() {
        // "40 px" is 58 px wide, more than the 40 px gap holds.
        let place = vertical_bracket(100.0, 140.0, SCREEN).expect("fits");
        assert_eq!(place.chip.0, 146.0);
    }

    #[test]
    fn with_no_room_past_the_second_guide_a_chip_goes_just_before_the_first() {
        let place = vertical_bracket(1850.0, 1890.0, SCREEN).expect("fits");
        assert_eq!(place.chip.0 + place.chip_width, 1844.0);
    }

    #[test]
    fn on_a_40_px_grid_of_vertical_guides_every_chip_shows_and_none_overlap() {
        let positions: Vec<f32> = (0..=10).map(|i| 100.0 + 40.0 * i as f32).collect();
        let pairs = pairs_at(Orientation::Vertical, &positions);
        let guides = guides_at(Orientation::Vertical, &positions);
        let places = lay_out_brackets(&pairs, &guides, SCREEN, FONT);
        let chips: Vec<Rect> = places
            .iter()
            .map(|place| chip_rect(place.expect("shown")))
            .collect();
        for (i, a) in chips.iter().enumerate() {
            for b in &chips[i + 1..] {
                assert_eq!(overlap(*a, *b), None, "{a:?} and {b:?}");
            }
        }
    }

    #[test]
    fn close_horizontal_guides_get_chips_that_do_not_overlap() {
        let positions = [100.0, 110.0, 120.0, 130.0];
        let pairs = pairs_at(Orientation::Horizontal, &positions);
        let guides = guides_at(Orientation::Horizontal, &positions);
        let places = lay_out_brackets(&pairs, &guides, SCREEN, FONT);
        let chips: Vec<Rect> = places
            .iter()
            .map(|place| chip_rect(place.expect("shown")))
            .collect();
        for (i, a) in chips.iter().enumerate() {
            for b in &chips[i + 1..] {
                assert_eq!(overlap(*a, *b), None, "{a:?} and {b:?}");
            }
        }
    }

    #[test]
    fn brackets_that_only_touch_share_a_row() {
        assert_eq!(first_fit_rows(&[(0.0, 40.0), (40.0, 80.0)]), vec![0, 0]);
    }

    #[test]
    fn a_bracket_overlapping_the_row_before_takes_the_next_row_and_frees_it() {
        let hulls = [(0.0, 104.0), (40.0, 144.0), (104.0, 160.0)];
        assert_eq!(first_fit_rows(&hulls), vec![0, 1, 0]);
    }

    #[test]
    fn a_bracket_whose_row_does_not_fit_the_frame_is_not_shown() {
        // 6 + 29 + 6 px for the labels, then 29 px of chip: 70 px, and more.
        let place = vertical_bracket(340.0, 600.0, rect(300.0, 100.0, 400.0, 60.0));
        assert_eq!(place, None);
    }

    #[test]
    fn a_bracket_mark_carries_its_distance_line_and_chip() {
        let pair = pairs_at(Orientation::Vertical, &[40.0, 412.5])[0];
        let place = BracketPlace {
            line: 1000.0,
            chip: (190.0, 985.5),
            chip_width: 74.0,
        };
        let mark = bracket_mark(&pair, place);
        assert_eq!(mark.kind, MarkKind::Bracket);
        assert!(mark.vertical);
        assert_eq!((mark.x, mark.bx, mark.y), (40.0, 412.5, 1000.0));
        assert_eq!((mark.chip_x, mark.chip_y, mark.width), (190.0, 985.5, 74.0));
        assert_eq!(mark.text, "372.5 px");
    }

    #[test]
    fn a_bracket_between_horizontal_guides_runs_in_y_with_its_line_at_an_x() {
        let pair = pairs_at(Orientation::Horizontal, &[52.0, 100.0])[0];
        let place = BracketPlace {
            line: 1800.0,
            chip: (1771.0, 61.5),
            chip_width: 58.0,
        };
        let mark = bracket_mark(&pair, place);
        assert!(!mark.vertical);
        assert_eq!((mark.y, mark.by, mark.x), (52.0, 100.0, 1800.0));
    }

    // ---- overlapping guide labels -------------------------------------

    /// A guide of `orientation` placed at `position` on `monitor`.
    fn placed_guide(monitor: usize, orientation: Orientation, position: f32) -> Annotation {
        let at = match orientation {
            Orientation::Vertical => Point {
                monitor,
                x: position,
                y: 80.0,
            },
            Orientation::Horizontal => Point {
                monitor,
                x: 80.0,
                y: position,
            },
        };
        Annotation {
            at,
            kind: AnnotationKind::Guide { orientation },
        }
    }

    /// Which guide labels on monitor 0 show, in placement order, with no
    /// export region unless `region` says otherwise.
    fn labels_shown(annotations: &[Annotation], region: Option<Rect>) -> Vec<bool> {
        placed_marks(annotations, 0, SCREEN, region, FONT, EditMarks::default())
            .iter()
            .map(|mark| !mark.text.is_empty())
            .collect()
    }

    #[test]
    fn a_label_past_the_frame_flips_to_the_other_side_of_its_anchor() {
        // As a guide's label goes above the bottom of the screen.
        assert_eq!(chip_axis(1080.0, 29.0, 1080.0, 2.0), 1045.0);
    }

    #[test]
    fn a_label_flipped_past_the_frame_start_is_kept_inside_it() {
        assert_eq!(chip_axis(20.0, 74.0, 100.0, 2.0), 2.0);
    }

    #[test]
    fn a_guide_label_lands_where_guide_line_draws_it() {
        // "x = 412" is 74 px wide: right of the guide, above the bottom.
        let guide = placed_guide(0, Orientation::Vertical, 412.0);
        let mark = annotation_mark(&guide, SCREEN, None, FONT);
        assert_eq!(
            (mark.chip_x, mark.chip_y, mark.width),
            (418.0, 1045.0, 74.0)
        );
    }

    #[test]
    fn the_label_of_a_guide_placed_after_a_close_one_is_hidden() {
        let guides = [
            placed_guide(0, Orientation::Vertical, 400.0),
            placed_guide(0, Orientation::Vertical, 440.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true, false]);
    }

    #[test]
    fn the_label_of_a_guide_placed_before_a_close_one_is_the_one_kept() {
        let guides = [
            placed_guide(0, Orientation::Vertical, 440.0),
            placed_guide(0, Orientation::Vertical, 400.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true, false]);
    }

    #[test]
    fn the_labels_of_guides_far_apart_both_show() {
        let guides = [
            placed_guide(0, Orientation::Vertical, 400.0),
            placed_guide(0, Orientation::Vertical, 500.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true, true]);
    }

    #[test]
    fn a_hidden_label_hides_no_later_one() {
        // Labels span 106–180, 146–220 and 186–260: the third overlaps only
        // the second, which is hidden.
        let guides = [
            placed_guide(0, Orientation::Vertical, 100.0),
            placed_guide(0, Orientation::Vertical, 140.0),
            placed_guide(0, Orientation::Vertical, 180.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true, false, true]);
    }

    #[test]
    fn with_three_close_guides_the_labels_shown_follow_the_placement_order() {
        // The middle one placed first hides both others.
        let guides = [
            placed_guide(0, Orientation::Vertical, 140.0),
            placed_guide(0, Orientation::Vertical, 100.0),
            placed_guide(0, Orientation::Vertical, 180.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true, false, false]);
    }

    #[test]
    fn the_label_of_a_horizontal_guide_placed_after_a_close_one_is_hidden() {
        let guides = [
            placed_guide(0, Orientation::Horizontal, 400.0),
            placed_guide(0, Orientation::Horizontal, 420.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true, false]);
    }

    #[test]
    fn close_guides_of_the_other_orientation_keep_their_labels() {
        let guides = [
            placed_guide(0, Orientation::Vertical, 400.0),
            placed_guide(0, Orientation::Horizontal, 400.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true, true]);
    }

    #[test]
    fn labels_meeting_in_the_bottom_right_corner_hide_the_later_one() {
        // The vertical guide's label flips left of it, at the bottom; the
        // horizontal one's sits at the right, and flips above it.
        let guides = [
            placed_guide(0, Orientation::Vertical, 1880.0),
            placed_guide(0, Orientation::Horizontal, 1060.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true, false]);
    }

    #[test]
    fn labels_in_the_same_columns_at_different_heights_both_show() {
        // "x = 1860" flips left, to 1772–1854 at the bottom; "y = 400" sits
        // at 1840–1914, far higher.
        let guides = [
            placed_guide(0, Orientation::Vertical, 1860.0),
            placed_guide(0, Orientation::Horizontal, 400.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true, true]);
    }

    #[test]
    fn a_close_guide_on_another_monitor_keeps_its_label() {
        let guides = [
            placed_guide(1, Orientation::Vertical, 400.0),
            placed_guide(0, Orientation::Vertical, 440.0),
        ];
        assert_eq!(labels_shown(&guides, None), vec![true]);
    }

    #[test]
    fn in_an_export_region_the_later_of_two_overlapping_labels_is_hidden() {
        // Both labels move to the bottom of the region, where they meet.
        let region = rect(300.0, 100.0, 400.0, 200.0);
        let guides = [
            placed_guide(0, Orientation::Vertical, 400.0),
            placed_guide(0, Orientation::Vertical, 440.0),
        ];
        assert_eq!(labels_shown(&guides, Some(region)), vec![true, false]);
    }

    #[test]
    fn a_guide_label_too_big_for_its_export_region_has_no_place() {
        // "x = 400", 74 px wide, does not fit a 40 px-wide region, so it
        // shows nowhere.
        let region = rect(390.0, 100.0, 40.0, 200.0);
        let guide = placed_guide(0, Orientation::Vertical, 400.0);
        let mark = annotation_mark(&guide, SCREEN, Some(region), FONT);
        assert_eq!(mark.text, "");
    }

    #[test]
    fn a_placed_guide_label_sits_the_label_offset_from_its_guide_and_the_edge() {
        // The offset the brackets clear the labels by.
        let guide = placed_guide(0, Orientation::Vertical, 412.0);
        let mark = annotation_mark(&guide, SCREEN, None, FONT);
        assert_eq!(mark.chip_x, 412.0 + GUIDE_LABEL_OFFSET);
        assert_eq!(mark.chip_y + FONT.height, 1080.0 - GUIDE_LABEL_OFFSET);
    }

    // ---- the edit mode's highlight -------------------------------------

    #[test]
    fn the_highlighted_annotation_is_marked_on_its_own_monitor_only() {
        let annotations = [
            placed_guide(1, Orientation::Vertical, 400.0),
            placed_guide(0, Orientation::Vertical, 100.0),
            placed_guide(0, Orientation::Vertical, 800.0),
        ];
        let highlighted = |monitor, index| {
            let edit = EditMarks {
                hot: Some((index, Grip::Line(Orientation::Vertical))),
                ..EditMarks::default()
            };
            placed_marks(&annotations, monitor, SCREEN, None, FONT, edit)
                .iter()
                .map(|mark| mark.highlighted)
                .collect::<Vec<_>>()
        };
        assert_eq!(highlighted(0, 2), vec![false, true]);
        assert_eq!(highlighted(0, 0), vec![false, false]);
        assert_eq!(highlighted(1, 0), vec![true]);
    }

    #[test]
    fn with_no_highlight_no_mark_is_highlighted() {
        let annotations = [placed_guide(0, Orientation::Vertical, 100.0)];
        let marks = placed_marks(&annotations, 0, SCREEN, None, FONT, EditMarks::default());
        assert!(marks.iter().all(|mark| !mark.highlighted));
    }

    // ---- moving annotations ---------------------------------------------

    fn placed_distance(a: (f32, f32), b: (f32, f32)) -> Annotation {
        Annotation {
            at: at(a.0, a.1),
            kind: AnnotationKind::Distance {
                to_x: b.0,
                to_y: b.1,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        }
    }

    /// A 100 x 50 rectangle at (100, 100) on `monitor`.
    fn placed_rect(monitor: usize) -> Annotation {
        Annotation {
            at: Point {
                monitor,
                x: 100.0,
                y: 100.0,
            },
            kind: AnnotationKind::Rect {
                width: 100.0,
                height: 50.0,
                mode: Mode::RectDrag,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        }
    }

    /// [`editing_in`] the crosshair mode, with the rectangle of
    /// [`placed_rect`] placed after the guide at x = 400, and the pointer
    /// at `(x, y)` on monitor 0.
    fn editing_with_rect(x: f32, y: f32) -> RulerState {
        let mut state = editing_in(Mode::Crosshair);
        state.add_annotation(placed_rect(0));
        state.pointer = Some(at(x, y));
        state
    }

    /// `state` moving the rectangle's left side, pressed at (101, 125).
    fn moving_left_side(mut state: RulerState) -> RulerState {
        assert!(state.start_move(at(101.0, 125.0)));
        state
    }

    #[test]
    fn a_vertical_side_or_guide_shows_a_left_right_pointer() {
        for grip in [
            Grip::Side(Side::Left),
            Grip::Side(Side::Right),
            Grip::Line(Orientation::Vertical),
        ] {
            assert_eq!(pointer_shape(grip), PointerShape::Ew, "{grip:?}");
        }
    }

    #[test]
    fn a_horizontal_side_or_guide_shows_an_up_down_pointer() {
        for grip in [
            Grip::Side(Side::Top),
            Grip::Side(Side::Bottom),
            Grip::Line(Orientation::Horizontal),
        ] {
            assert_eq!(pointer_shape(grip), PointerShape::Ns, "{grip:?}");
        }
    }

    #[test]
    fn each_corner_shows_the_diagonal_through_it() {
        assert_eq!(
            pointer_shape(Grip::Corner(Corner::TopLeft)),
            PointerShape::Nwse
        );
        assert_eq!(
            pointer_shape(Grip::Corner(Corner::BottomRight)),
            PointerShape::Nwse
        );
        assert_eq!(
            pointer_shape(Grip::Corner(Corner::TopRight)),
            PointerShape::Nesw
        );
        assert_eq!(
            pointer_shape(Grip::Corner(Corner::BottomLeft)),
            PointerShape::Nesw
        );
    }

    #[test]
    fn a_point_or_a_distance_end_shows_the_move_pointer() {
        for grip in [Grip::Point, Grip::End(End::A), Grip::End(End::B)] {
            assert_eq!(pointer_shape(grip), PointerShape::Move, "{grip:?}");
        }
    }

    #[test]
    fn a_distance_connector_keeps_the_arrow_as_it_moves_nothing() {
        assert_eq!(pointer_shape(Grip::Connector), PointerShape::Arrow);
    }

    #[test]
    fn a_guide_line_and_a_distance_connector_have_no_handle() {
        assert_eq!(handle(Grip::Line(Orientation::Vertical)), Handle::None);
        assert_eq!(handle(Grip::Connector), Handle::None);
        assert_eq!(handle(Grip::Side(Side::Top)), Handle::Top);
        assert_eq!(handle(Grip::Corner(Corner::BottomLeft)), Handle::BottomLeft);
    }

    #[test]
    fn outside_the_edit_mode_nothing_is_marked() {
        let mut state = editing_with_rect(101.0, 125.0);
        state.release_edit_key();
        let editing = edit_mode(&state, false, false);
        let marks = edit_marks(&state, editing, Some(0), false);
        assert_eq!(marks, EditMarks::default());
        assert_eq!(marks.pointer_shape_on(0), PointerShape::Arrow);
    }

    #[test]
    fn in_the_edit_mode_the_part_under_the_pointer_is_hot_on_the_hovered_monitor() {
        let state = editing_with_rect(101.0, 125.0);
        let marks = edit_marks(&state, edit_mode(&state, false, false), Some(0), false);
        assert_eq!(marks.handles_on, Some(0));
        assert_eq!(marks.hot, Some((1, Grip::Side(Side::Left))));
        assert_eq!(marks.pointer_shape_on(0), PointerShape::Ew);
        assert_eq!(marks.pointer_shape_on(1), PointerShape::Arrow);
    }

    #[test]
    fn in_the_edit_mode_off_every_annotation_only_the_handles_show() {
        let state = editing_with_rect(150.0, 125.0);
        let marks = edit_marks(&state, edit_mode(&state, false, false), Some(0), false);
        assert_eq!(marks.handles_on, Some(0));
        assert_eq!(marks.hot, None);
        assert_eq!(marks.pointer_shape_on(0), PointerShape::Arrow);
    }

    #[test]
    fn with_the_pointer_off_every_window_nothing_is_hot() {
        // The pointer left the window at (101, 125), over the left side.
        let state = editing_with_rect(101.0, 125.0);
        let marks = edit_marks(&state, edit_mode(&state, false, false), None, false);
        assert_eq!(marks, EditMarks::default());
    }

    #[test]
    fn making_the_export_image_shows_no_handles() {
        let state = editing_with_rect(101.0, 125.0);
        let marks = edit_marks(&state, edit_mode(&state, false, true), Some(0), false);
        assert_eq!(marks, EditMarks::default());
    }

    #[test]
    fn during_a_move_the_moved_part_stays_hot_once_ctrl_is_released() {
        let mut state = moving_left_side(editing_with_rect(101.0, 125.0));
        state.release_edit_key();
        // The press is in progress, which keeps the edit mode off.
        let marks = edit_marks(&state, edit_mode(&state, true, false), None, false);
        assert_eq!(marks.handles_on, Some(0));
        assert_eq!(marks.hot, Some((1, Grip::Side(Side::Left))));
        assert_eq!(marks.pointer_shape_on(0), PointerShape::Ew);
    }

    #[test]
    fn during_a_move_the_hot_part_follows_the_rectangle_turning_over() {
        let mut state = moving_left_side(editing_with_rect(101.0, 125.0));
        let turned = Annotation {
            at: at(200.0, 100.0),
            kind: AnnotationKind::Rect {
                width: 50.0,
                height: 50.0,
                mode: Mode::RectDrag,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        };
        state.move_to(turned, Grip::Side(Side::Right));
        let marks = edit_marks(&state, false, Some(0), false);
        assert_eq!(marks.hot, Some((1, Grip::Side(Side::Right))));
    }

    #[test]
    fn the_hovered_monitors_annotations_show_handles_but_guides() {
        let annotations = [
            placed_guide(0, Orientation::Vertical, 400.0),
            placed_rect(0),
        ];
        let edit = EditMarks {
            handles_on: Some(0),
            ..EditMarks::default()
        };
        let marks = placed_marks(&annotations, 0, SCREEN, None, FONT, edit);
        let handles: Vec<bool> = marks.iter().map(|mark| mark.handles).collect();
        assert_eq!(handles, vec![false, true]);
        let other = placed_marks(&[placed_rect(1)], 1, SCREEN, None, FONT, edit);
        assert!(!other[0].handles, "another monitor's");
    }

    #[test]
    fn the_hot_annotation_is_highlighted_with_its_hot_handle_filled() {
        let annotations = [placed_rect(0), placed_rect(0)];
        let edit = EditMarks {
            handles_on: Some(0),
            hot: Some((1, Grip::Corner(Corner::TopRight))),
            hot_on: Some(0),
        };
        let marks = placed_marks(&annotations, 0, SCREEN, None, FONT, edit);
        assert_eq!(
            marks
                .iter()
                .map(|mark| (mark.highlighted, mark.hot_handle))
                .collect::<Vec<_>>(),
            vec![(false, Handle::None), (true, Handle::TopRight)]
        );
    }

    #[test]
    fn a_move_does_not_follow_the_pointer_within_a_clicks_reach() {
        let state = moving_left_side(editing_with_rect(101.0, 125.0));
        let moving = state.moving().unwrap();
        let press = Some((101.0, 125.0));
        assert!(!move_follows(moving, press, at(103.0, 127.0)));
        assert!(move_follows(moving, press, at(106.0, 125.0)));
    }

    #[test]
    fn a_move_that_travelled_follows_the_pointer_back_to_its_press() {
        let mut state = moving_left_side(editing_with_rect(101.0, 125.0));
        let annotation = state.annotations[1].clone();
        state.move_to(annotation, Grip::Side(Side::Left));
        let moving = state.moving().unwrap();
        assert!(move_follows(moving, Some((101.0, 125.0)), at(101.0, 125.0)));
    }

    #[test]
    fn a_move_does_not_follow_the_pointer_onto_another_monitor() {
        let state = moving_left_side(editing_with_rect(101.0, 125.0));
        let moving = state.moving().unwrap();
        let elsewhere = Point {
            monitor: 1,
            x: 300.0,
            y: 300.0,
        };
        assert!(!move_follows(moving, Some((101.0, 125.0)), elsewhere));
    }

    #[test]
    fn esc_cancels_a_move_before_any_other_step() {
        let mut state = moving_left_side(editing_with_rect(101.0, 125.0));
        state.drag.has_selection = true;
        assert_eq!(escape_step(&state), EscapeStep::CancelMove);
        state.cancel_move();
        assert_eq!(escape_step(&state), EscapeStep::DropSelection);
    }

    #[test]
    fn during_a_move_the_live_measurement_stays_hidden_once_ctrl_is_released() {
        let mut state = moving_left_side(editing_with_rect(101.0, 125.0));
        state.release_edit_key();
        let editing = edit_mode(&state, true, false);
        assert_eq!(live_layer(&state, editing), LiveLayer::Move(MOVE_HINT));
    }

    #[test]
    fn with_shift_a_moved_rectangle_hints_at_guides_only() {
        let mut state = moving_left_side(editing_with_rect(101.0, 125.0));
        state.hold_guides_only();
        assert_eq!(live_layer(&state, false), LiveLayer::Move(GUIDES_ONLY_HINT));
    }

    #[test]
    fn with_shift_a_moved_guide_keeps_the_move_hint_as_it_snaps_to_edges() {
        let mut state = editing_with_rect(401.0, 300.0);
        assert!(state.start_move(at(401.0, 300.0)));
        state.hold_guides_only();
        assert_eq!(live_layer(&state, false), LiveLayer::Move(MOVE_HINT));
    }

    #[test]
    fn the_session_help_says_ctrl_and_a_drag_move_a_handle() {
        let session = help_lines(Mode::Crosshair, true);
        assert!(
            session
                .iter()
                .any(|l| names_key(l, "Ctrl") && l.contains("drag") && l.contains("move")),
            "{session:?}"
        );
    }

    #[test]
    fn the_edit_hint_says_a_drag_moves_and_a_right_click_removes() {
        assert!(names_key(EDIT_HINT, "Ctrl"));
        assert!(EDIT_HINT.contains("drag a handle or a guide to move it"));
        assert!(EDIT_HINT.contains("right-click removes"));
    }

    #[test]
    fn z_during_a_move_only_cancels_it() {
        let mut state = moving_left_side(editing_with_rect(101.0, 125.0));
        state.set_distance_anchor(Some(at(5.0, 5.0)));
        assert_eq!(undo_step(&state, false), UndoStep::CancelMove);
        assert_eq!(undo_step(&state, true), UndoStep::CancelMove, "redo too");
        state.cancel_move();
        assert_eq!(undo_step(&state, false), UndoStep::DropAnchor);
        assert_eq!(undo_step(&state, true), UndoStep::Redo);
    }

    #[test]
    fn with_no_move_or_half_placed_distance_z_undoes() {
        let state = editing_with_rect(101.0, 125.0);
        assert_eq!(undo_step(&state, false), UndoStep::Undo);
    }

    #[test]
    fn ctrl_c_during_a_move_copies_nothing() {
        let mut state = moving_left_side(editing_with_rect(101.0, 125.0));
        assert_eq!(copy_step(&state), CopyStep::Ignore);
        state.cancel_move();
        assert_eq!(copy_step(&state), CopyStep::Annotations);
    }

    #[test]
    fn ctrl_c_in_quick_mode_copies_the_measurement() {
        let state = RulerState::new(85.0, false);
        assert_eq!(copy_step(&state), CopyStep::Measurement);
    }

    #[test]
    fn during_a_move_the_pointer_on_another_monitor_is_ignored() {
        let state = moving_left_side(editing_with_rect(101.0, 125.0));
        assert!(held_elsewhere(&state, 1));
        assert!(!held_elsewhere(&state, 0));
    }

    #[test]
    fn with_nothing_held_the_pointer_is_followed_on_every_monitor() {
        let state = editing_with_rect(101.0, 125.0);
        assert!(!held_elsewhere(&state, 1));
    }

    #[test]
    fn each_pointer_shape_sets_the_matching_window_cursor() {
        assert_eq!(cursor_icon(PointerShape::Arrow), CursorIcon::Default);
        assert_eq!(cursor_icon(PointerShape::Move), CursorIcon::Move);
        assert_eq!(cursor_icon(PointerShape::Ew), CursorIcon::EwResize);
        assert_eq!(cursor_icon(PointerShape::Ns), CursorIcon::NsResize);
        assert_eq!(cursor_icon(PointerShape::Nwse), CursorIcon::NwseResize);
        assert_eq!(cursor_icon(PointerShape::Nesw), CursorIcon::NeswResize);
    }

    /// A 2x capture, 20 logical px square, with no edge map yet.
    fn blank_surface() -> Surface {
        Surface::new(
            0,
            ruler_core::geometry::MonitorGeometry {
                name: "TEST".to_string(),
                position: (0, 0),
                size: (40, 40),
                scale: 2.0,
                is_primary: true,
            },
            RgbaImage::new(40, 40),
        )
    }

    #[test]
    fn a_move_in_the_colour_mode_measures_to_guides_only_with_shift() {
        // A crosshair, whose rays measure to guides only, which need no
        // edge map: the colour mode itself measures to edges.
        let mut state = RulerState::new(85.0, false);
        state.set_session(true);
        state.set_mode(Mode::ColorPicker);
        state.add_annotation(Annotation {
            at: at(5.0, 5.0),
            kind: AnnotationKind::Crosshair {
                north: 0.0,
                south: 20.0,
                west: 0.0,
                east: 20.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        });
        state.press_edit_key();
        assert!(state.start_move(at(5.0, 5.0)));
        state.hold_guides_only();
        let moved = moved_by_pointer(
            &state,
            &blank_surface(),
            &mut KernelCache::new(),
            Some((5.0, 5.0)),
            at(12.0, 6.0),
        );
        let (annotation, _) = moved.expect("measured to guides only");
        assert_eq!(
            annotation.kind,
            AnnotationKind::Crosshair {
                north: 0.0,
                south: 20.0,
                west: 0.0,
                east: 20.0,
                measured_to: MeasuredTo::GuidesOnly,
            }
        );
        assert_eq!((annotation.at.x, annotation.at.y), (12.0, 6.0));
    }

    #[test]
    fn a_move_within_a_clicks_reach_moves_nothing_yet() {
        let state = moving_left_side(editing_with_rect(101.0, 125.0));
        let moved = moved_by_pointer(
            &state,
            &blank_surface(),
            &mut KernelCache::new(),
            Some((101.0, 125.0)),
            at(103.0, 125.0),
        );
        assert_eq!(moved, None);
    }

    #[test]
    fn over_the_panel_nothing_is_hot() {
        let state = editing_with_rect(101.0, 125.0);
        let marks = edit_marks(&state, edit_mode(&state, false, false), Some(0), true);
        assert_eq!(marks.handles_on, Some(0), "the handles still show");
        assert_eq!(marks.hot, None);
        assert_eq!(marks.pointer_shape_on(0), PointerShape::Arrow);
    }
}
