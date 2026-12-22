//! Which placed annotation, and which part of it, lies under a point: what
//! a right-click in a session removes, what the edit mode highlights, and
//! what a drag in the edit mode moves. Also where that part goes when it is
//! dragged.
//!
//! Pure geometry in a monitor's logical px. An annotation is hit only on its
//! own monitor, and only where it is drawn as a line or a point: a
//! rectangle's inside is not part of it, so that a rectangle drawn inside a
//! container can be reached without hitting the container. The brackets
//! between guides follow from the guides and are not annotations, so they
//! are never hit.

use crate::geometry::Point;
use crate::state::{Annotation, AnnotationKind, MeasuredTo, Orientation};

/// How far from a line a point still hits it: a rectangle's side, a guide,
/// a distance's connector. Lines are drawn 1 px wide, so this leaves a few
/// px of slack either side, as wide as a hand can aim at without care.
pub const LINE_REACH: f32 = 6.0;

/// How far from a point a click still hits it: a crosshair's centre, a
/// colour sample, a distance's end points, a rectangle's corners. Wider than
/// [`LINE_REACH`]: a point is drawn a few px across and is harder to land on
/// than a line that can be met anywhere along its length.
pub const POINT_REACH: f32 = 10.0;

/// The part of an annotation under a point: what a drag there moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grip {
    /// A crosshair's or a colour sample's point.
    Point,
    /// One end of a distance.
    End(End),
    /// A rectangle's side, grabbed anywhere along it: it moves across.
    Side(Side),
    /// A rectangle's corner: it moves both of its sides.
    Corner(Corner),
    /// A guide's line: it moves across, along its own axis.
    Line(Orientation),
    /// A distance's connector. It is hit, so it is highlighted and a
    /// right-click removes the distance, but a drag on it moves nothing.
    Connector,
}

/// One end of a distance: A, its `at`, or B, its `to_x`, `to_y`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    A,
    B,
}

/// One side of a rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Top,
    Right,
    Bottom,
}

/// One corner of a rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomRight,
    BottomLeft,
}

impl Grip {
    /// Whether a drag on it moves anything: all but a distance's connector.
    pub fn moves(self) -> bool {
        self != Grip::Connector
    }
}

impl Corner {
    /// The two sides that meet at this corner: its vertical one, left or
    /// right, then its horizontal one, top or bottom.
    pub fn sides(self) -> (Side, Side) {
        match self {
            Corner::TopLeft => (Side::Left, Side::Top),
            Corner::TopRight => (Side::Right, Side::Top),
            Corner::BottomRight => (Side::Right, Side::Bottom),
            Corner::BottomLeft => (Side::Left, Side::Bottom),
        }
    }

    /// The corner where `vertical`, left or right, meets `horizontal`, top
    /// or bottom.
    fn of(vertical: Side, horizontal: Side) -> Corner {
        match (vertical, horizontal) {
            (Side::Left, Side::Top) => Corner::TopLeft,
            (Side::Right, Side::Top) => Corner::TopRight,
            (Side::Right, Side::Bottom) => Corner::BottomRight,
            // (Left, Bottom): a caller passes a vertical side, then a
            // horizontal one.
            _ => Corner::BottomLeft,
        }
    }
}

impl Annotation {
    /// Whether `point` hits this annotation: see the module doc for where
    /// each kind can be hit.
    pub fn hits(&self, point: Point) -> bool {
        self.grip_at(point).is_some()
    }

    /// The part of this annotation `point` hits, if any:
    ///
    /// - a rectangle: the nearest of its handles within [`POINT_REACH`], at
    ///   its corners and the middles of its sides, a side's middle gripping
    ///   the side; else a side within [`LINE_REACH`] of it, anywhere along
    ///   it. Near a corner the corner wins, at a side's middle the side, even
    ///   on a rectangle too small for a side to stretch past its corners'
    ///   reach. Never deeper inside than [`LINE_REACH`] from every side,
    ///   which is the inside;
    /// - a distance: an end point within [`POINT_REACH`], else its connector
    ///   within [`LINE_REACH`];
    /// - a crosshair or a colour sample: its point, within [`POINT_REACH`];
    /// - a guide: its line, within [`LINE_REACH`].
    ///
    /// Where two parts of one annotation are in reach, as on a small
    /// rectangle or a short distance, the nearer wins.
    pub fn grip_at(&self, point: Point) -> Option<Grip> {
        if point.monitor != self.at.monitor {
            return None;
        }
        let p = (point.x, point.y);
        let at = (self.at.x, self.at.y);
        match &self.kind {
            AnnotationKind::Rect { width, height, .. } => rect_grip(p, at, (*width, *height)),
            AnnotationKind::Guide { orientation } => {
                let position = orientation.position(self.at);
                let across = orientation.position(point);
                ((across - position).abs() <= LINE_REACH).then_some(Grip::Line(*orientation))
            }
            AnnotationKind::Distance { to_x, to_y, .. } => {
                let to = (*to_x, *to_y);
                let (to_a, to_b) = (distance(p, at), distance(p, to));
                if to_a.min(to_b) <= POINT_REACH {
                    Some(Grip::End(if to_a <= to_b { End::A } else { End::B }))
                } else {
                    (segment_distance(p, at, to) <= LINE_REACH).then_some(Grip::Connector)
                }
            }
            AnnotationKind::Crosshair { .. } | AnnotationKind::Color { .. } => {
                (distance(p, at) <= POINT_REACH).then_some(Grip::Point)
            }
        }
    }

    /// This annotation with the part `grip` names dragged to `to`, a point
    /// on its monitor, and measured to `measured_to`; and the grip that
    /// names the dragged part on the moved annotation. `to` is where the
    /// part lands, already snapped by the caller.
    ///
    /// - A guide moves across, to `to`'s x when vertical, its y when
    ///   horizontal.
    /// - A rectangle's side moves across to `to`, and a corner moves both of
    ///   its sides; the opposite sides stay. A side dragged past the
    ///   opposite one turns the rectangle over, so that its width and height
    ///   stay positive: the grip it returns is then the opposite side or
    ///   corner.
    /// - A distance's end moves to `to`, and the other end stays.
    /// - A point moves to `to`. A crosshair's rays move with it, unmeasured:
    ///   the caller casts them again where it lands, as a colour sample's
    ///   caller samples again.
    /// - A connector moves nothing.
    ///
    /// A crosshair takes `measured_to`. A rectangle or a distance keeps some
    /// of what it was measured to, so it is guides only when it was and
    /// `measured_to` is too ([`MeasuredTo::both`]). The others measure to
    /// nothing.
    pub fn moved(
        &self,
        mut grip: Grip,
        to: (f32, f32),
        measured_to: MeasuredTo,
    ) -> (Annotation, Grip) {
        let mut moved = self.clone();
        match (&mut moved.kind, grip) {
            (AnnotationKind::Guide { orientation }, Grip::Line(_)) => {
                let position = orientation.position(Point {
                    x: to.0,
                    y: to.1,
                    ..self.at
                });
                moved.at = orientation.moved_to(self.at, position);
            }
            (
                AnnotationKind::Rect {
                    width,
                    height,
                    measured_to: rect_measured_to,
                    ..
                },
                Grip::Side(_) | Grip::Corner(_),
            ) => {
                let (vertical, horizontal) = match grip {
                    Grip::Side(side @ (Side::Left | Side::Right)) => (Some(side), None),
                    Grip::Side(side) => (None, Some(side)),
                    Grip::Corner(corner) => {
                        let (vertical, horizontal) = corner.sides();
                        (Some(vertical), Some(horizontal))
                    }
                    _ => (None, None),
                };
                let (x, new_vertical) = drag_side(vertical, (self.at.x, *width), to.0);
                let (y, new_horizontal) = drag_side(horizontal, (self.at.y, *height), to.1);
                moved.at.x = x.0;
                moved.at.y = y.0;
                (*width, *height) = (x.1, y.1);
                *rect_measured_to = rect_measured_to.both(measured_to);
                grip = match (new_vertical, new_horizontal) {
                    (Some(vertical), Some(horizontal)) => {
                        Grip::Corner(Corner::of(vertical, horizontal))
                    }
                    (Some(side), None) | (None, Some(side)) => Grip::Side(side),
                    (None, None) => grip,
                };
            }
            (
                AnnotationKind::Distance {
                    to_x,
                    to_y,
                    measured_to: distance_measured_to,
                },
                Grip::End(end),
            ) => {
                match end {
                    End::A => (moved.at.x, moved.at.y) = to,
                    End::B => (*to_x, *to_y) = to,
                }
                *distance_measured_to = distance_measured_to.both(measured_to);
            }
            (
                AnnotationKind::Crosshair {
                    north,
                    south,
                    west,
                    east,
                    measured_to: crosshair_measured_to,
                },
                Grip::Point,
            ) => {
                let (dx, dy) = (to.0 - self.at.x, to.1 - self.at.y);
                (*north, *south, *west, *east) = (*north + dy, *south + dy, *west + dx, *east + dx);
                *crosshair_measured_to = measured_to;
                (moved.at.x, moved.at.y) = to;
            }
            (AnnotationKind::Color { .. }, Grip::Point) => (moved.at.x, moved.at.y) = to,
            // A connector, or a grip of another kind of annotation: a grip
            // only ever comes from `grip_at` on this annotation.
            _ => {}
        }
        (moved, grip)
    }
}

/// The part of a rectangle at `at`, `size` wide and high, that `p` hits:
/// see [`Annotation::grip_at`].
fn rect_grip(p: (f32, f32), at: (f32, f32), size: (f32, f32)) -> Option<Grip> {
    let (left, top) = at;
    let (right, bottom) = (left + size.0, top + size.1);
    let inside = left + LINE_REACH < p.0
        && p.0 < right - LINE_REACH
        && top + LINE_REACH < p.1
        && p.1 < bottom - LINE_REACH;
    if inside {
        return None;
    }
    let nearest = |grips: &[(Grip, f32)], reach: f32| {
        grips
            .iter()
            .filter(|(_, away)| *away <= reach)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(grip, _)| *grip)
    };
    let (middle_x, middle_y) = ((left + right) / 2.0, (top + bottom) / 2.0);
    // The handles: the corners first, which win a tie.
    let handles = [
        (Grip::Corner(Corner::TopLeft), distance(p, (left, top))),
        (Grip::Corner(Corner::TopRight), distance(p, (right, top))),
        (
            Grip::Corner(Corner::BottomRight),
            distance(p, (right, bottom)),
        ),
        (
            Grip::Corner(Corner::BottomLeft),
            distance(p, (left, bottom)),
        ),
        (Grip::Side(Side::Left), distance(p, (left, middle_y))),
        (Grip::Side(Side::Top), distance(p, (middle_x, top))),
        (Grip::Side(Side::Right), distance(p, (right, middle_y))),
        (Grip::Side(Side::Bottom), distance(p, (middle_x, bottom))),
    ];
    let sides = [
        (
            Grip::Side(Side::Left),
            segment_distance(p, (left, top), (left, bottom)),
        ),
        (
            Grip::Side(Side::Top),
            segment_distance(p, (left, top), (right, top)),
        ),
        (
            Grip::Side(Side::Right),
            segment_distance(p, (right, top), (right, bottom)),
        ),
        (
            Grip::Side(Side::Bottom),
            segment_distance(p, (left, bottom), (right, bottom)),
        ),
    ];
    nearest(&handles, POINT_REACH).or_else(|| nearest(&sides, LINE_REACH))
}

/// One axis of a rectangle, `(start, length)`, with its `side` on that axis,
/// if it is dragged, moved to `to`, while the opposite side stays. Returns
/// the axis, its length kept positive, and the side the dragged one is now:
/// the opposite side once it has been dragged past it.
fn drag_side(
    side: Option<Side>,
    (start, length): (f32, f32),
    to: f32,
) -> ((f32, f32), Option<Side>) {
    let Some(side) = side else {
        return ((start, length), None);
    };
    let (fixed, low) = match side {
        Side::Left | Side::Top => (start + length, true),
        Side::Right | Side::Bottom => (start, false),
    };
    // Turned over when the dragged side is now on the other side of the
    // fixed one.
    let turned = if low { to > fixed } else { to < fixed };
    let side = if turned { side.opposite() } else { side };
    ((fixed.min(to), (fixed - to).abs()), Some(side))
}

impl Side {
    /// The side across the rectangle from this one.
    fn opposite(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
            Side::Top => Side::Bottom,
            Side::Bottom => Side::Top,
        }
    }
}

/// The index of the annotation `point` hits, the most recently placed one
/// when several do: it is drawn on top. `None` when it hits none.
pub fn topmost_hit(annotations: &[Annotation], point: Point) -> Option<usize> {
    topmost_grip(annotations, point).map(|(index, _)| index)
}

/// [`topmost_hit`], with the part of it `point` hits.
pub fn topmost_grip(annotations: &[Annotation], point: Point) -> Option<(usize, Grip)> {
    annotations
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, annotation)| annotation.grip_at(point).map(|grip| (index, grip)))
}

/// The distance between two points.
fn distance(a: (f32, f32), b: (f32, f32)) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// The distance from `p` to the segment from `a` to `b`, which may be a
/// single point.
fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length_squared = dx * dx + dy * dy;
    if length_squared == 0.0 {
        return distance(p, a);
    }
    // Where the perpendicular from `p` meets the line, kept on the segment.
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length_squared).clamp(0.0, 1.0);
    distance(p, (a.0 + t * dx, a.1 + t * dy))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Sample;
    use crate::state::{MeasuredTo, RulerState};

    fn on(monitor: usize, x: f32, y: f32) -> Point {
        Point { monitor, x, y }
    }

    fn at(x: f32, y: f32) -> Point {
        on(0, x, y)
    }

    /// A 100 × 50 rectangle at (100, 100) on monitor 0.
    fn rectangle() -> Annotation {
        Annotation::test_rect(100.0, 100.0, 100.0, 50.0)
    }

    fn guide(orientation: Orientation, x: f32, y: f32) -> Annotation {
        Annotation {
            at: at(x, y),
            kind: AnnotationKind::Guide { orientation },
        }
    }

    /// A distance from (100, 100) to (200, 200) on monitor 0.
    fn diagonal() -> Annotation {
        Annotation {
            at: at(100.0, 100.0),
            kind: AnnotationKind::Distance {
                to_x: 200.0,
                to_y: 200.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        }
    }

    fn crosshair(x: f32, y: f32) -> Annotation {
        Annotation {
            at: at(x, y),
            kind: AnnotationKind::Crosshair {
                north: y - 40.0,
                south: y + 40.0,
                west: x - 60.0,
                east: x + 60.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        }
    }

    fn colour(x: f32, y: f32) -> Annotation {
        Annotation {
            at: at(x, y),
            kind: AnnotationKind::Color {
                sample: Sample::from_rgb(10, 20, 30),
                radius: 0.0,
            },
        }
    }

    #[test]
    fn a_rectangle_is_hit_on_its_outline() {
        let rect = rectangle();
        assert!(rect.hits(at(150.0, 100.0)), "on the top side");
        assert!(rect.hits(at(150.0, 105.0)), "just inside the top side");
        assert!(rect.hits(at(206.0, 125.0)), "just outside the right side");
        assert!(rect.hits(at(100.0, 150.0)), "on a corner");
    }

    #[test]
    fn a_rectangle_is_not_hit_inside() {
        assert!(!rectangle().hits(at(150.0, 125.0)));
        assert!(
            !rectangle().hits(at(107.0, 125.0)),
            "past the reach of the left side"
        );
    }

    #[test]
    fn a_rectangle_is_not_hit_beyond_the_reach_of_its_outline() {
        // 7 px above the top side, away from its middle's handle.
        assert!(!rectangle().hits(at(125.0, 93.0)));
        // 8 px off both sides, diagonally: past a corner's reach too.
        assert!(
            !rectangle().hits(at(208.0, 158.0)),
            "off the corner diagonally"
        );
    }

    #[test]
    fn a_line_rectangle_is_hit_along_its_line() {
        let line = Annotation::test_rect(100.0, 100.0, 100.0, 0.0);
        // Away from the handle at its middle, x = 150.
        assert!(line.hits(at(125.0, 104.0)));
        assert!(!line.hits(at(125.0, 107.0)));
    }

    #[test]
    fn an_annotation_on_another_monitor_is_not_hit() {
        for annotation in [
            rectangle(),
            guide(Orientation::Vertical, 150.0, 0.0),
            diagonal(),
            crosshair(150.0, 100.0),
            colour(150.0, 100.0),
        ] {
            assert!(!annotation.hits(on(1, 150.0, 100.0)), "{annotation:?}");
        }
    }

    #[test]
    fn a_guide_is_hit_anywhere_along_its_line() {
        let vertical = guide(Orientation::Vertical, 400.0, 80.0);
        assert!(vertical.hits(at(406.0, 900.0)));
        assert!(!vertical.hits(at(407.0, 80.0)));

        let horizontal = guide(Orientation::Horizontal, 80.0, 300.0);
        assert!(horizontal.hits(at(1500.0, 294.0)));
        assert!(!horizontal.hits(at(80.0, 293.0)));
    }

    #[test]
    fn a_distance_is_hit_on_its_end_points() {
        assert!(diagonal().hits(at(92.0, 94.0)), "near point A");
        assert!(diagonal().hits(at(208.0, 206.0)), "near point B");
        assert!(
            !diagonal().hits(at(88.0, 92.0)),
            "past the reach of point A"
        );
    }

    #[test]
    fn a_distance_is_hit_along_its_connector() {
        // 4 px off the line, along its normal, at its middle.
        assert!(diagonal().hits(at(153.0, 147.0)));
        // 7 px off it.
        assert!(!diagonal().hits(at(155.0, 145.0)));
    }

    #[test]
    fn a_crosshair_is_hit_on_its_point_only() {
        let placed = crosshair(300.0, 200.0);
        assert!(placed.hits(at(306.0, 208.0)));
        assert!(!placed.hits(at(311.0, 200.0)));
        assert!(!placed.hits(at(340.0, 200.0)), "not along its rays");
    }

    #[test]
    fn a_colour_sample_is_hit_on_its_point() {
        let placed = colour(300.0, 200.0);
        assert!(placed.hits(at(300.0, 190.0)));
        assert!(!placed.hits(at(300.0, 189.0)));
    }

    #[test]
    fn the_most_recently_placed_of_several_hits_wins() {
        let annotations = [
            rectangle(),
            guide(Orientation::Vertical, 150.0, 0.0),
            crosshair(500.0, 500.0),
        ];
        assert_eq!(topmost_hit(&annotations, at(150.0, 100.0)), Some(1));
    }

    #[test]
    fn a_point_on_nothing_hits_nothing() {
        let annotations = [rectangle(), crosshair(500.0, 500.0)];
        assert_eq!(topmost_hit(&annotations, at(150.0, 125.0)), None);
        assert_eq!(topmost_hit(&[], at(150.0, 125.0)), None);
    }

    #[test]
    fn the_bracket_between_two_guides_is_never_hit() {
        // Two vertical guides 400 px apart: their bracket runs between them,
        // but only the guides themselves are annotations.
        let mut state = RulerState::new(85.0, false);
        state.add_annotation(guide(Orientation::Vertical, 100.0, 0.0));
        state.add_annotation(guide(Orientation::Vertical, 500.0, 0.0));
        assert_eq!(state.guide_pairs().len(), 1);
        assert_eq!(topmost_hit(&state.annotations, at(300.0, 1040.0)), None);
    }

    // ---- grips ----------------------------------------------------------

    fn grip(annotation: &Annotation, x: f32, y: f32) -> Option<Grip> {
        annotation.grip_at(at(x, y))
    }

    #[test]
    fn a_rectangle_side_is_gripped_anywhere_along_it() {
        let rect = rectangle();
        assert_eq!(grip(&rect, 97.0, 125.0), Some(Grip::Side(Side::Left)));
        assert_eq!(grip(&rect, 150.0, 103.0), Some(Grip::Side(Side::Top)));
        assert_eq!(grip(&rect, 205.0, 125.0), Some(Grip::Side(Side::Right)));
        assert_eq!(grip(&rect, 170.0, 150.0), Some(Grip::Side(Side::Bottom)));
    }

    #[test]
    fn a_rectangle_corner_wins_over_its_two_sides() {
        // 3 px in from both the left and the top side.
        let rect = rectangle();
        assert_eq!(
            grip(&rect, 103.0, 103.0),
            Some(Grip::Corner(Corner::TopLeft))
        );
        assert_eq!(
            grip(&rect, 198.0, 102.0),
            Some(Grip::Corner(Corner::TopRight))
        );
        assert_eq!(
            grip(&rect, 201.0, 151.0),
            Some(Grip::Corner(Corner::BottomRight))
        );
        assert_eq!(
            grip(&rect, 99.0, 148.0),
            Some(Grip::Corner(Corner::BottomLeft))
        );
    }

    #[test]
    fn a_side_is_gripped_within_the_point_reach_of_its_middle() {
        // 8 px above the middle of the top side: past a line's reach, within
        // its handle's.
        assert_eq!(grip(&rectangle(), 150.0, 92.0), Some(Grip::Side(Side::Top)));
    }

    #[test]
    fn a_side_is_not_gripped_past_the_point_reach_of_its_middle() {
        // 11 px above the middle of the top side.
        assert_eq!(grip(&rectangle(), 150.0, 89.0), None);
    }

    #[test]
    fn on_a_small_rectangle_the_middle_of_a_side_grips_the_side() {
        // 16 px high: every point of its left side is within a corner's
        // reach.
        let small = Annotation::test_rect(100.0, 100.0, 100.0, 16.0);
        assert_eq!(grip(&small, 100.0, 108.0), Some(Grip::Side(Side::Left)));
        assert_eq!(
            grip(&small, 100.0, 102.0),
            Some(Grip::Corner(Corner::TopLeft))
        );
    }

    #[test]
    fn a_rectangle_corner_is_gripped_within_the_point_reach_off_its_sides() {
        // 7 px off both sides, diagonally: past the reach of a line, within
        // that of a point.
        assert_eq!(
            grip(&rectangle(), 93.0, 93.0),
            Some(Grip::Corner(Corner::TopLeft))
        );
        assert_eq!(grip(&rectangle(), 92.0, 92.0), None);
    }

    #[test]
    fn a_rectangle_corner_does_not_reach_into_its_inside() {
        // 7 px in from both sides, under 10 px from the corner.
        assert_eq!(grip(&rectangle(), 107.0, 107.0), None);
    }

    #[test]
    fn on_a_thin_rectangle_the_nearer_side_is_gripped() {
        // 4 px high: both sides are in reach across it.
        let thin = Annotation::test_rect(100.0, 100.0, 100.0, 4.0);
        assert_eq!(grip(&thin, 150.0, 101.0), Some(Grip::Side(Side::Top)));
        assert_eq!(grip(&thin, 150.0, 103.0), Some(Grip::Side(Side::Bottom)));
    }

    #[test]
    fn a_distance_is_gripped_by_its_end_points() {
        assert_eq!(grip(&diagonal(), 94.0, 96.0), Some(Grip::End(End::A)));
        assert_eq!(grip(&diagonal(), 205.0, 203.0), Some(Grip::End(End::B)));
    }

    #[test]
    fn on_a_short_distance_the_nearer_end_is_gripped() {
        let short = Annotation {
            at: at(100.0, 100.0),
            kind: AnnotationKind::Distance {
                to_x: 106.0,
                to_y: 100.0,
                measured_to: MeasuredTo::EdgesAndGuides,
            },
        };
        assert_eq!(grip(&short, 102.0, 100.0), Some(Grip::End(End::A)));
        assert_eq!(grip(&short, 104.0, 100.0), Some(Grip::End(End::B)));
    }

    #[test]
    fn a_distance_connector_is_gripped_but_moves_nothing() {
        let connector = grip(&diagonal(), 153.0, 147.0);
        assert_eq!(connector, Some(Grip::Connector));
        assert!(!Grip::Connector.moves());
    }

    #[test]
    fn every_grip_but_a_connector_moves() {
        for grip in [
            Grip::Point,
            Grip::End(End::A),
            Grip::Side(Side::Left),
            Grip::Corner(Corner::TopLeft),
            Grip::Line(Orientation::Vertical),
        ] {
            assert!(grip.moves(), "{grip:?}");
        }
    }

    #[test]
    fn a_crosshair_and_a_colour_sample_are_gripped_by_their_point() {
        assert_eq!(
            grip(&crosshair(300.0, 200.0), 306.0, 208.0),
            Some(Grip::Point)
        );
        assert_eq!(grip(&colour(300.0, 200.0), 300.0, 190.0), Some(Grip::Point));
    }

    #[test]
    fn a_guide_is_gripped_by_its_line_with_its_orientation() {
        let vertical = guide(Orientation::Vertical, 400.0, 80.0);
        assert_eq!(
            grip(&vertical, 404.0, 700.0),
            Some(Grip::Line(Orientation::Vertical))
        );
        let horizontal = guide(Orientation::Horizontal, 80.0, 300.0);
        assert_eq!(
            grip(&horizontal, 900.0, 297.0),
            Some(Grip::Line(Orientation::Horizontal))
        );
    }

    #[test]
    fn the_most_recently_placed_of_several_gripped_wins_with_its_part() {
        let annotations = [
            rectangle(),
            guide(Orientation::Horizontal, 0.0, 100.0),
            crosshair(500.0, 500.0),
        ];
        // On the rectangle's top-left corner and on the guide.
        assert_eq!(
            topmost_grip(&annotations, at(100.0, 100.0)),
            Some((1, Grip::Line(Orientation::Horizontal)))
        );
        assert_eq!(
            topmost_grip(&annotations[..1], at(100.0, 100.0)),
            Some((0, Grip::Corner(Corner::TopLeft)))
        );
    }

    // ---- moves ----------------------------------------------------------

    const EDGES: MeasuredTo = MeasuredTo::EdgesAndGuides;
    const GUIDES: MeasuredTo = MeasuredTo::GuidesOnly;

    /// `annotation`'s rectangle: its corner and size.
    fn rect_of(annotation: &Annotation) -> (f32, f32, f32, f32) {
        match annotation.kind {
            AnnotationKind::Rect { width, height, .. } => {
                (annotation.at.x, annotation.at.y, width, height)
            }
            _ => panic!("not a rectangle: {annotation:?}"),
        }
    }

    fn measured_to(annotation: &Annotation) -> MeasuredTo {
        annotation.kind.measured_to()
    }

    #[test]
    fn a_moved_vertical_guide_moves_across_only() {
        let placed = guide(Orientation::Vertical, 400.0, 80.0);
        let grip = Grip::Line(Orientation::Vertical);
        let (moved, now) = placed.moved(grip, (420.0, 300.0), EDGES);
        assert_eq!((moved.at.x, moved.at.y), (420.0, 80.0));
        assert_eq!(now, grip);
    }

    #[test]
    fn a_moved_horizontal_guide_moves_across_only() {
        let placed = guide(Orientation::Horizontal, 80.0, 300.0);
        let grip = Grip::Line(Orientation::Horizontal);
        let (moved, _) = placed.moved(grip, (900.0, 310.5), EDGES);
        assert_eq!((moved.at.x, moved.at.y), (80.0, 310.5));
    }

    #[test]
    fn a_moved_rectangle_side_moves_across_and_the_others_stay() {
        let left = Grip::Side(Side::Left);
        let (moved, now) = rectangle().moved(left, (90.0, 500.0), EDGES);
        assert_eq!(rect_of(&moved), (90.0, 100.0, 110.0, 50.0));
        assert_eq!(now, left);

        let bottom = Grip::Side(Side::Bottom);
        let (moved, _) = rectangle().moved(bottom, (0.0, 170.0), EDGES);
        assert_eq!(rect_of(&moved), (100.0, 100.0, 100.0, 70.0));
    }

    #[test]
    fn a_moved_rectangle_corner_moves_both_of_its_sides() {
        let corner = Grip::Corner(Corner::TopRight);
        let (moved, now) = rectangle().moved(corner, (230.0, 90.0), EDGES);
        assert_eq!(rect_of(&moved), (100.0, 90.0, 130.0, 60.0));
        assert_eq!(now, corner);
    }

    #[test]
    fn a_side_moved_past_the_opposite_one_turns_the_rectangle_over() {
        // The left side at x = 100 dragged past the right one at 200.
        let (moved, now) = rectangle().moved(Grip::Side(Side::Left), (250.0, 0.0), EDGES);
        assert_eq!(rect_of(&moved), (200.0, 100.0, 50.0, 50.0));
        assert_eq!(now, Grip::Side(Side::Right));
    }

    #[test]
    fn a_corner_moved_past_one_opposite_side_turns_over_on_that_axis_only() {
        let (moved, now) = rectangle().moved(Grip::Corner(Corner::TopLeft), (250.0, 120.0), EDGES);
        assert_eq!(rect_of(&moved), (200.0, 120.0, 50.0, 30.0));
        assert_eq!(now, Grip::Corner(Corner::TopRight));
    }

    #[test]
    fn a_corner_moved_past_both_opposite_sides_turns_over_both_ways() {
        let (moved, now) = rectangle().moved(Grip::Corner(Corner::TopLeft), (250.0, 200.0), EDGES);
        assert_eq!(rect_of(&moved), (200.0, 150.0, 50.0, 50.0));
        assert_eq!(now, Grip::Corner(Corner::BottomRight));
    }

    #[test]
    fn a_moved_distance_end_moves_and_the_other_end_stays() {
        let (moved, _) = diagonal().moved(Grip::End(End::B), (250.0, 120.0), EDGES);
        assert_eq!((moved.at.x, moved.at.y), (100.0, 100.0));
        assert!(matches!(
            moved.kind,
            AnnotationKind::Distance {
                to_x: 250.0,
                to_y: 120.0,
                ..
            }
        ));

        let (moved, _) = diagonal().moved(Grip::End(End::A), (40.0, 60.0), EDGES);
        assert_eq!((moved.at.x, moved.at.y), (40.0, 60.0));
        assert!(matches!(
            moved.kind,
            AnnotationKind::Distance {
                to_x: 200.0,
                to_y: 200.0,
                ..
            }
        ));
    }

    #[test]
    fn a_moved_crosshair_takes_its_rays_along_and_the_moves_measured_to() {
        let (moved, _) = crosshair(300.0, 200.0).moved(Grip::Point, (310.0, 195.0), GUIDES);
        assert_eq!((moved.at.x, moved.at.y), (310.0, 195.0));
        assert_eq!(
            moved.kind,
            AnnotationKind::Crosshair {
                north: 155.0,
                south: 235.0,
                west: 250.0,
                east: 370.0,
                measured_to: GUIDES,
            }
        );
    }

    #[test]
    fn a_moved_colour_sample_keeps_its_sample_for_its_caller_to_take_again() {
        let (moved, _) = colour(300.0, 200.0).moved(Grip::Point, (12.0, 34.0), EDGES);
        assert_eq!((moved.at.x, moved.at.y), (12.0, 34.0));
        assert_eq!(moved.kind, colour(300.0, 200.0).kind);
    }

    #[test]
    fn a_connector_moves_nothing() {
        let (moved, now) = diagonal().moved(Grip::Connector, (0.0, 0.0), EDGES);
        assert_eq!(moved, diagonal());
        assert_eq!(now, Grip::Connector);
    }

    /// `annotation` with what it was measured to set to `measured_to`.
    fn measured(mut annotation: Annotation, to: MeasuredTo) -> Annotation {
        match &mut annotation.kind {
            AnnotationKind::Rect { measured_to, .. }
            | AnnotationKind::Distance { measured_to, .. }
            | AnnotationKind::Crosshair { measured_to, .. } => *measured_to = to,
            _ => {}
        }
        annotation
    }

    #[test]
    fn a_moved_rectangle_stays_guides_only_only_when_moved_with_shift_too() {
        let side = Grip::Side(Side::Left);
        let to = (90.0, 0.0);
        let guides_only = measured(rectangle(), GUIDES);
        assert_eq!(measured_to(&guides_only.moved(side, to, GUIDES).0), GUIDES);
        assert_eq!(measured_to(&guides_only.moved(side, to, EDGES).0), EDGES);
        assert_eq!(measured_to(&rectangle().moved(side, to, GUIDES).0), EDGES);
    }

    #[test]
    fn a_moved_distance_stays_guides_only_only_when_moved_with_shift_too() {
        let end = Grip::End(End::B);
        let to = (250.0, 120.0);
        let guides_only = measured(diagonal(), GUIDES);
        assert_eq!(measured_to(&guides_only.moved(end, to, GUIDES).0), GUIDES);
        assert_eq!(measured_to(&guides_only.moved(end, to, EDGES).0), EDGES);
        assert_eq!(measured_to(&diagonal().moved(end, to, GUIDES).0), EDGES);
    }

    #[test]
    fn a_moved_crosshair_measures_to_what_the_move_did() {
        let guides_only = measured(crosshair(300.0, 200.0), GUIDES);
        let to = (310.0, 200.0);
        assert_eq!(
            measured_to(&guides_only.moved(Grip::Point, to, EDGES).0),
            EDGES
        );
        let placed = crosshair(300.0, 200.0);
        assert_eq!(
            measured_to(&placed.moved(Grip::Point, to, GUIDES).0),
            GUIDES
        );
    }
}
