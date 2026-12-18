//! Which placed annotation lies under a point: what a right-click in a
//! session removes, and what the edit mode highlights.
//!
//! Pure geometry in a monitor's logical px. An annotation is hit only on its
//! own monitor, and only where it is drawn as a line or a point: a
//! rectangle's inside is not part of it, so that a rectangle drawn inside a
//! container can be reached without hitting the container. The brackets
//! between guides follow from the guides and are not annotations, so they
//! are never hit.

use crate::geometry::Point;
use crate::state::{Annotation, AnnotationKind, Orientation};

/// How far from a line a point still hits it: a rectangle's side, a guide,
/// a distance's connector. Lines are drawn 1 px wide, so this leaves a few
/// px of slack either side, as wide as a hand can aim at without care.
pub const LINE_REACH: f32 = 6.0;

/// How far from a point a click still hits it: a crosshair's centre, a
/// colour sample, a distance's end points. Wider than [`LINE_REACH`]: a
/// point is drawn a few px across and is harder to land on than a line
/// that can be met anywhere along its length.
pub const POINT_REACH: f32 = 10.0;

impl Annotation {
    /// Whether `point` hits this annotation: see the module doc for where
    /// each kind can be hit.
    pub fn hits(&self, point: Point) -> bool {
        if point.monitor != self.at.monitor {
            return false;
        }
        let p = (point.x, point.y);
        let at = (self.at.x, self.at.y);
        match &self.kind {
            AnnotationKind::Rect { width, height, .. } => {
                let (left, top) = at;
                let (right, bottom) = (left + width, top + height);
                let corners = [(left, top), (right, top), (right, bottom), (left, bottom)];
                (0..4).any(|i| segment_distance(p, corners[i], corners[(i + 1) % 4]) <= LINE_REACH)
            }
            AnnotationKind::Guide { orientation } => {
                let position = orientation.position(self.at);
                let across = match orientation {
                    Orientation::Vertical => point.x,
                    Orientation::Horizontal => point.y,
                };
                (across - position).abs() <= LINE_REACH
            }
            AnnotationKind::Distance { to_x, to_y, .. } => {
                let to = (*to_x, *to_y);
                distance(p, at) <= POINT_REACH
                    || distance(p, to) <= POINT_REACH
                    || segment_distance(p, at, to) <= LINE_REACH
            }
            AnnotationKind::Crosshair { .. } | AnnotationKind::Color { .. } => {
                distance(p, at) <= POINT_REACH
            }
        }
    }
}

/// The index of the annotation `point` hits, the most recently placed one
/// when several do: it is drawn on top. `None` when it hits none.
pub fn topmost_hit(annotations: &[Annotation], point: Point) -> Option<usize> {
    annotations
        .iter()
        .rposition(|annotation| annotation.hits(point))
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
        assert!(!rectangle().hits(at(150.0, 93.0)));
        assert!(
            !rectangle().hits(at(206.0, 157.0)),
            "off the corner diagonally"
        );
    }

    #[test]
    fn a_line_rectangle_is_hit_along_its_line() {
        let line = Annotation::test_rect(100.0, 100.0, 100.0, 0.0);
        assert!(line.hits(at(150.0, 104.0)));
        assert!(!line.hits(at(150.0, 107.0)));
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
}
