//! One monitor as the UI sees it: its capture, its geometry and whatever
//! analysis has finished for it, with the conversions between the window's
//! logical pixels (where the pointer and all drawing live) and the capture's
//! image pixels (where the edge map lives).
//!
//! Guides take part in measuring here too, as edges do: rays stop at them and
//! snapping catches them. They are in logical px, so they are compared with
//! the rays and snaps once these are back in logical px, and never go
//! through the image px of the edge map.

use std::sync::Arc;

use image::RgbaImage;
use ruler_core::boundary::{Axis, Bounds};
use ruler_core::color::{KernelCache, Sample};
use ruler_core::edges::EdgeMap;
use ruler_core::geometry::{scale_from_widths, MonitorGeometry, Rect};
use ruler_core::hit::Grip;
use ruler_core::measure::{self, PixelRect};
use ruler_core::regions::RegionMap;
use ruler_core::state::{Annotation, AnnotationKind, Guide, MeasuredTo, Orientation};

/// Crosshair ray lengths from the cursor to the nearest edge or guide,
/// logical px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogicalRays {
    pub north: f32,
    pub south: f32,
    pub west: f32,
    pub east: f32,
}

impl LogicalRays {
    /// The measured `(width, height)`.
    pub fn size(self) -> (f32, f32) {
        (self.west + self.east, self.north + self.south)
    }

    /// A crosshair at `(x, y)` with these rays, measured to `measured_to`,
    /// as it is placed: its rays stored as their ends.
    pub fn crosshair(self, (x, y): (f32, f32), measured_to: MeasuredTo) -> AnnotationKind {
        AnnotationKind::Crosshair {
            north: y - self.north,
            south: y + self.south,
            west: x - self.west,
            east: x + self.east,
            measured_to,
        }
    }
}

/// What a point being placed or moved snaps to: within `radius` logical px,
/// onto what `measured_to` says, edges and guides or guides only, `guides`
/// being every monitor's placed guides. See [`Surface::snap`].
pub struct Snapping<'a> {
    pub radius: f32,
    pub guides: &'a [Guide],
    pub measured_to: MeasuredTo,
}

pub struct Surface {
    /// Index of this monitor, as `Point`/`Rect` record it.
    pub monitor: usize,
    pub geometry: MonitorGeometry,
    /// Shared with the analysis thread.
    pub image: Arc<RgbaImage>,
    /// `None` until the first analysis for this monitor lands.
    pub edges: Option<EdgeMap>,
    /// Connected regions between edges, for container detection; built
    /// alongside `edges`.
    pub regions: Option<RegionMap>,
}

impl Surface {
    pub fn new(monitor: usize, geometry: MonitorGeometry, image: RgbaImage) -> Self {
        Self {
            monitor,
            geometry,
            image: Arc::new(image),
            edges: None,
            regions: None,
        }
    }

    /// Re-derives the scale from how wide the window really is.
    ///
    /// The window system is the authority on logical size: the screenshot is
    /// stretched over the window, so image px per logical px is exactly the
    /// ratio of the two widths, whatever scale the capture backend guessed.
    pub fn reconcile_scale(&mut self, window_logical_width: f32) {
        if let Some(scale) = scale_from_widths(self.image.width() as usize, window_logical_width) {
            self.geometry.scale = scale;
        }
    }

    /// The image pixel under a logical point, clamped into the image.
    pub fn logical_to_pixel(&self, x: f32, y: f32) -> (u32, u32) {
        let (ix, iy) = self.geometry.logical_to_image(x, y);
        let clamp = |v: f32, len: u32| (v.max(0.0) as u32).min(len.saturating_sub(1));
        (
            clamp(ix, self.image.width()),
            clamp(iy, self.image.height()),
        )
    }

    /// Rays from a logical point to what `measured_to` stops them at in each
    /// direction: the nearest edge or guide, or the nearest guide only, or
    /// else the screen's boundary. `guides` may hold other monitors' guides,
    /// which are left out.
    ///
    /// `None` while the edge map is not ready, unless measuring to guides
    /// only, which needs no edge map: rays that ignored the edges not found
    /// yet would be a silently wrong measurement.
    ///
    /// Each ray ends on its edge's boundary (see `ruler_core::boundary`), so
    /// the span is exact whichever pixel of the edge the map marked. A
    /// boundary can sit inside the cursor's own pixel; that ray is then empty
    /// rather than pointing backwards.
    pub fn rays_at(
        &self,
        x: f32,
        y: f32,
        guides: &[Guide],
        measured_to: MeasuredTo,
    ) -> Option<LogicalRays> {
        let bounds = match measured_to {
            MeasuredTo::EdgesAndGuides => {
                let edges = self.edges.as_ref()?;
                let (px, py) = self.logical_to_pixel(x, y);
                self.logical_bounds(measure::measure_around(edges, &self.image, px, py))
            }
            MeasuredTo::GuidesOnly => self.screen_bounds(),
        };
        let bounds = self.stop_at_guides(bounds, x, y, guides);
        Some(LogicalRays {
            north: (y - bounds.top).max(0.0),
            south: (bounds.bottom - y).max(0.0),
            west: (x - bounds.left).max(0.0),
            east: (bounds.right - x).max(0.0),
        })
    }

    /// `bounds` around a logical point, moved in onto the nearest of this
    /// monitor's guides on each side that has one nearer. A guide through
    /// the point itself stops neither side, as an edge under the cursor does
    /// not.
    fn stop_at_guides(&self, mut bounds: Bounds, x: f32, y: f32, guides: &[Guide]) -> Bounds {
        for guide in guides.iter().filter(|g| g.monitor == self.monitor) {
            let p = guide.position;
            match guide.orientation {
                Orientation::Vertical if p < x => bounds.left = bounds.left.max(p),
                Orientation::Vertical if p > x => bounds.right = bounds.right.min(p),
                Orientation::Horizontal if p < y => bounds.top = bounds.top.max(p),
                Orientation::Horizontal if p > y => bounds.bottom = bounds.bottom.min(p),
                _ => {}
            }
        }
        bounds
    }

    /// The whole monitor, as logical bounds: where a ray that meets nothing
    /// ends.
    fn screen_bounds(&self) -> Bounds {
        self.logical_bounds(Bounds {
            left: 0.0,
            top: 0.0,
            right: self.image.width() as f32,
            bottom: self.image.height() as f32,
        })
    }
}

impl Surface {
    /// Pulls a logical point onto what `measured_to` snaps to within
    /// `radius` logical px: nearby edges and this monitor's guides, or its
    /// guides only. `guides` may hold other monitors' guides, which are left
    /// out.
    ///
    /// `None` when nothing was in range, so an unmoved point is never
    /// mistaken for a snapped one. Each axis snaps on its own, which is what
    /// makes dragging onto a UI border predictable, and on each the nearer
    /// of an edge and a guide wins ([`nearer`]). Edges snap only once the
    /// edge map is ready; guides need none.
    pub fn snap(
        &self,
        x: f32,
        y: f32,
        radius: f32,
        guides: &[Guide],
        measured_to: MeasuredTo,
    ) -> Option<(f32, f32)> {
        let (snap_x, snap_y) = self.snap_axes(x, y, radius, guides, measured_to);
        if snap_x.is_none() && snap_y.is_none() {
            return None;
        }
        Some((snap_x.unwrap_or(x), snap_y.unwrap_or(y)))
    }

    /// [`Self::snap`], telling the axes apart: where x snaps, if it does,
    /// and where y does. For a rectangle's side being moved, which snaps on
    /// its own axis only, as a guide does, and its corner, each of whose
    /// sides snaps on its own.
    pub fn snap_axes(
        &self,
        x: f32,
        y: f32,
        radius: f32,
        guides: &[Guide],
        measured_to: MeasuredTo,
    ) -> (Option<f32>, Option<f32>) {
        if radius <= 0.0 {
            return (None, None);
        }
        let (edge_x, edge_y) = match measured_to {
            MeasuredTo::EdgesAndGuides => self.snap_to_edges(x, y, radius),
            MeasuredTo::GuidesOnly => (None, None),
        };
        let guide_x = self.nearest_guide(Orientation::Vertical, x, radius, guides);
        let guide_y = self.nearest_guide(Orientation::Horizontal, y, radius, guides);
        (nearer(x, guide_x, edge_x), nearer(y, guide_y, edge_y))
    }

    /// The edge x snaps onto near a logical point, and the one y snaps onto,
    /// within `radius` logical px, each `None` when there is none in range or
    /// the edge map is not ready.
    fn snap_to_edges(&self, x: f32, y: f32, radius: f32) -> (Option<f32>, Option<f32>) {
        let Some(edges) = self.edges.as_ref() else {
            return (None, None);
        };
        let Some((radius, band)) = self.snap_reach(radius) else {
            return (None, None);
        };
        let (ix, iy) = self.geometry.logical_to_image(x, y);
        let Some((sx, sy)) =
            measure::snap_axes_to_boundary(edges, &self.image, ix, iy, radius, band)
        else {
            return (None, None);
        };
        (
            sx.map(|sx| self.geometry.image_to_logical(sx, iy).0),
            sy.map(|sy| self.geometry.image_to_logical(ix, sy).1),
        )
    }

    /// The position of this monitor's guide of `orientation` nearest to
    /// `from`, a logical x for a vertical guide or y for a horizontal one,
    /// within `radius`.
    fn nearest_guide(
        &self,
        orientation: Orientation,
        from: f32,
        radius: f32,
        guides: &[Guide],
    ) -> Option<f32> {
        let away = |position: f32| (position - from).abs();
        guides
            .iter()
            .filter(|g| g.monitor == self.monitor && g.orientation == orientation)
            .map(|g| g.position)
            .filter(|&position| away(position) <= radius)
            .min_by(|a, b| away(*a).total_cmp(&away(*b)))
    }

    /// Where a guide through a logical point snaps, within `radius` logical
    /// px: the x of a vertical guide onto a vertical edge, the y of a
    /// horizontal guide onto a horizontal edge.
    ///
    /// `None` when no such edge is in range (or the edge map is not ready):
    /// the guide then follows the cursor.
    pub fn snap_guide(&self, orientation: Orientation, x: f32, y: f32, radius: f32) -> Option<f32> {
        let edges = self.edges.as_ref()?;
        let (radius, band) = self.snap_reach(radius)?;
        let (ix, iy) = self.geometry.logical_to_image(x, y);
        // A vertical guide moves along a row, in x; a horizontal one along a
        // column, in y.
        let along = match orientation {
            Orientation::Vertical => Axis::Horizontal,
            Orientation::Horizontal => Axis::Vertical,
        };
        let snapped =
            measure::snap_line_to_boundary(edges, &self.image, ix, iy, along, radius, band)?;
        Some(match orientation {
            Orientation::Vertical => self.geometry.image_to_logical(snapped, iy).0,
            Orientation::Horizontal => self.geometry.image_to_logical(ix, snapped).1,
        })
    }

    /// A snap radius in logical px as the image px search reach: the radius,
    /// and the perpendicular band, which grows with density so snapping feels
    /// the same on a 2x panel as on a 1x one. `None` for a radius that never
    /// snaps.
    fn snap_reach(&self, radius: f32) -> Option<(u32, u32)> {
        if radius <= 0.0 {
            return None;
        }
        let scale = self.geometry.sanitised_scale();
        let radius = (radius * scale).ceil() as u32;
        let band = scale.ceil().max(1.0) as u32;
        Some((radius, band))
    }

    /// `annotation`, a placed annotation on this monitor, with the part
    /// `grip` names dragged to the logical point `(x, y)`, and the grip that
    /// names that part on the moved annotation ([`Annotation::moved`]).
    ///
    /// The point is first kept on this monitor ([`Self::on_screen`]): the
    /// window that took the press goes on getting the pointer's moves past
    /// its edges, in its own coordinates. The part then lands and measures as it does when it is
    /// placed, snapping as `snapping` says:
    ///
    /// - a guide snaps across, onto an edge running its way
    ///   ([`Self::snap_guide`]), with or without Shift, as when placed;
    /// - a rectangle's side snaps on its own axis, and a corner on each axis
    ///   ([`Self::snap_axes`]);
    /// - a distance's end snaps as a distance's point does ([`Self::snap`]);
    /// - a crosshair's point follows the pointer, and its rays are cast again
    ///   where it lands ([`Self::rays_at`]);
    /// - a colour sample samples again where it lands, over its own radius
    ///   ([`Self::sample`]).
    ///
    /// `None` when the part cannot land there: a crosshair whose rays wait
    /// for the edge map. Its caller keeps it where it was.
    pub fn move_annotation(
        &self,
        kernels: &mut KernelCache,
        annotation: &Annotation,
        grip: Grip,
        (x, y): (f32, f32),
        snapping: &Snapping,
    ) -> Option<(Annotation, Grip)> {
        let screen = self.on_screen(grip);
        let x = x.clamp(screen.left, screen.right);
        let y = y.clamp(screen.top, screen.bottom);
        let Snapping {
            radius,
            guides,
            measured_to,
        } = *snapping;
        // Taken once, at the pointer: sampled again at the pixel centre it
        // lands on, a fractional scale could round to the pixel before.
        let sample = match annotation.kind {
            AnnotationKind::Color { radius, .. } => Some(self.sample(kernels, x, y, radius)),
            _ => None,
        };
        let to = match (grip, &sample) {
            (Grip::Line(orientation), _) => {
                let snapped = self.snap_guide(orientation, x, y, radius);
                match (orientation, snapped) {
                    (Orientation::Vertical, Some(snapped)) => (snapped, y),
                    (Orientation::Horizontal, Some(snapped)) => (x, snapped),
                    (_, None) => (x, y),
                }
            }
            (Grip::Side(_) | Grip::Corner(_), _) => {
                let (snap_x, snap_y) = self.snap_axes(x, y, radius, guides, measured_to);
                (snap_x.unwrap_or(x), snap_y.unwrap_or(y))
            }
            (Grip::End(_), _) => self
                .snap(x, y, radius, guides, measured_to)
                .unwrap_or((x, y)),
            (Grip::Point, Some((centre, _))) => *centre,
            (Grip::Point, None) | (Grip::Connector, _) => (x, y),
        };
        let (mut moved, grip) = annotation.moved(grip, to, measured_to);
        match &mut moved.kind {
            AnnotationKind::Crosshair { .. } => {
                let rays = self.rays_at(to.0, to.1, guides, measured_to)?;
                moved.kind = rays.crosshair(to, measured_to);
            }
            AnnotationKind::Color {
                sample: moved_sample,
                ..
            } => {
                if let Some((_, sample)) = sample {
                    *moved_sample = sample;
                }
            }
            _ => {}
        }
        Some((moved, grip))
    }

    /// Where on this monitor the part `grip` names can go, as logical
    /// bounds. A rectangle's side or corner lies between pixels, so it
    /// reaches the screen's outer edge and measures the whole screen. A
    /// guide, a distance's end or a point marks the pixel after it, so it
    /// stops on the last pixel: one further would be off the screen.
    fn on_screen(&self, grip: Grip) -> Bounds {
        let last = match grip {
            Grip::Side(_) | Grip::Corner(_) => 0.0,
            _ => 1.0,
        };
        self.logical_bounds(Bounds {
            left: 0.0,
            top: 0.0,
            // Never below the left and top, which `clamp` would panic on.
            right: (self.image.width() as f32 - last).max(0.0),
            bottom: (self.image.height() as f32 - last).max(0.0),
        })
    }

    /// Bounding box of the UI container under a logical point.
    pub fn container_at(&self, x: f32, y: f32) -> Option<Rect> {
        let (px, py) = self.logical_to_pixel(x, y);
        let stats = self.regions.as_ref()?.container_at(px, py)?;
        let bounds =
            measure::region_bounds(&self.image, stats.x, stats.y, stats.width, stats.height);
        Some(self.logical_rect(bounds))
    }

    /// Tightens a logical rectangle onto the content it encloses. The rect is
    /// returned unchanged while the edge map is not ready.
    pub fn shrink(&self, rect: Rect) -> Rect {
        let Some(edges) = self.edges.as_ref() else {
            return rect;
        };
        let (x0, y0) = self.geometry.logical_to_image(rect.x, rect.y);
        let (x1, y1) = self
            .geometry
            .logical_to_image(rect.x + rect.width, rect.y + rect.height);
        let pixels = PixelRect::from_corners(
            x0.round() as i32,
            y0.round() as i32,
            x1.round() as i32,
            y1.round() as i32,
            self.image.width().saturating_sub(1),
            self.image.height().saturating_sub(1),
        );
        self.logical_rect(measure::shrink_to_bounds(edges, &self.image, pixels))
    }

    /// The colour under a logical point, averaged over `radius` logical px,
    /// and the logical position of the pixel it was centred on (so the
    /// marker sits on a real pixel, not between two).
    pub fn sample(
        &self,
        kernels: &mut KernelCache,
        x: f32,
        y: f32,
        radius: f32,
    ) -> ((f32, f32), Sample) {
        let (px, py) = self.logical_to_pixel(x, y);
        let radius = (radius.max(0.0) * self.geometry.sanitised_scale()).round() as u32;
        let sample = kernels.sample(&self.image, px, py, radius);
        (self.geometry.image_to_logical(px as f32, py as f32), sample)
    }

    /// Image-pixel boundaries as logical ones on this monitor.
    fn logical_bounds(&self, bounds: Bounds) -> Bounds {
        let (left, top) = self.geometry.image_to_logical(bounds.left, bounds.top);
        let (right, bottom) = self.geometry.image_to_logical(bounds.right, bounds.bottom);
        Bounds {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Image-pixel boundaries as a logical rectangle on this monitor.
    fn logical_rect(&self, bounds: Bounds) -> Rect {
        let bounds = self.logical_bounds(bounds);
        Rect {
            monitor: self.monitor,
            x: bounds.left,
            y: bounds.top,
            width: bounds.width(),
            height: bounds.height(),
        }
    }
}

/// The nearer to `from` of a guide and an edge one axis snaps onto. At the
/// same distance, the guide, which was placed on purpose.
fn nearer(from: f32, guide: Option<f32>, edge: Option<f32>) -> Option<f32> {
    let away = |position: f32| (position - from).abs();
    match (guide, edge) {
        (Some(guide), Some(edge)) if away(edge) < away(guide) => Some(edge),
        (guide, edge) => guide.or(edge),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDGES: MeasuredTo = MeasuredTo::EdgesAndGuides;
    const GUIDES: MeasuredTo = MeasuredTo::GuidesOnly;

    fn surface(width: u32, height: u32, scale: f32) -> Surface {
        Surface::new(
            0,
            MonitorGeometry {
                name: "TEST".to_string(),
                position: (0, 0),
                size: (width, height),
                scale,
                is_primary: true,
            },
            RgbaImage::new(width, height),
        )
    }

    #[test]
    fn rays_wait_for_the_edge_map() {
        assert_eq!(surface(10, 10, 1.0).rays_at(5.0, 5.0, &[], EDGES), None);
    }

    #[test]
    fn rays_are_reported_in_logical_pixels() {
        // A 2x capture: an edge column 8 image px right of the cursor is 4
        // logical px away.
        let mut s = surface(20, 20, 2.0);
        let mut edges = vec![false; 400];
        for y in 0..20 {
            edges[y * 20 + 18] = true;
        }
        s.edges = EdgeMap::new(20, 20, edges);

        let rays = s.rays_at(5.0, 5.0, &[], EDGES).expect("edge map present");
        assert_eq!(rays.east, 4.0);
    }

    #[test]
    fn logical_points_off_the_image_are_clamped() {
        let s = surface(10, 10, 1.0);
        assert_eq!(s.logical_to_pixel(-5.0, 50.0), (0, 9));
    }

    #[test]
    fn scale_follows_the_real_window_width() {
        // Capture claimed 1x, but the 3840 px capture fills a 1920 px window.
        let mut s = surface(3840, 2160, 1.0);
        s.reconcile_scale(1920.0);
        assert_eq!(s.geometry.scale, 2.0);
        // A nonsensical width leaves it alone.
        s.reconcile_scale(0.0);
        assert_eq!(s.geometry.scale, 2.0);
    }

    /// An edge map with one vertical edge column at image x = `column`.
    fn with_column(mut s: Surface, column: u32) -> Surface {
        let (w, h) = (s.image.width(), s.image.height());
        let data = (0..w * h).map(|i| i % w == column).collect();
        s.edges = EdgeMap::new(w, h, data);
        s
    }

    #[test]
    fn snapping_pulls_onto_an_edge_within_the_radius() {
        let s = with_column(surface(40, 40, 1.0), 20);
        let (x, y) = s.snap(17.0, 10.0, 5.0, &[], EDGES).expect("edge in range");
        assert_eq!((x, y), (20.0, 10.0), "snaps in x, keeps y");
        assert_eq!(
            s.snap(10.0, 10.0, 5.0, &[], EDGES),
            None,
            "edge out of range"
        );
        assert_eq!(
            s.snap(19.0, 10.0, 0.0, &[], EDGES),
            None,
            "a zero radius never snaps"
        );
    }

    #[test]
    fn the_snap_radius_is_logical() {
        // At 2x, 5 logical px reach 10 image px: an edge 8 image px away.
        let s = with_column(surface(40, 40, 2.0), 20);
        let (x, _) = s.snap(6.0, 5.0, 5.0, &[], EDGES).expect("edge in range");
        assert_eq!(x, 10.0);
    }

    #[test]
    fn a_vertical_guide_snaps_in_logical_px_onto_a_vertical_edge() {
        // At 2x, the edge column at image x = 20 is logical x = 10.
        let s = with_column(surface(40, 40, 2.0), 20);
        assert_eq!(
            s.snap_guide(Orientation::Vertical, 7.0, 5.0, 5.0),
            Some(10.0)
        );
    }

    #[test]
    fn a_guide_with_its_edge_out_of_range_does_not_snap() {
        // At 2x, the edge at logical x = 10 is 8 logical px from x = 2.
        let s = with_column(surface(40, 40, 2.0), 20);
        assert_eq!(s.snap_guide(Orientation::Vertical, 2.0, 5.0, 5.0), None);
    }

    #[test]
    fn a_horizontal_guide_ignores_a_vertical_edge() {
        let s = with_column(surface(40, 40, 1.0), 20);
        assert_eq!(s.snap_guide(Orientation::Horizontal, 19.0, 10.0, 5.0), None);
    }

    #[test]
    fn a_guide_waits_for_the_edge_map() {
        let s = surface(40, 40, 1.0);
        assert_eq!(s.snap_guide(Orientation::Vertical, 5.0, 5.0, 5.0), None);
    }

    #[test]
    fn the_rect_tools_wait_for_the_analysis() {
        let s = surface(10, 10, 1.0);
        assert_eq!(s.container_at(5.0, 5.0), None);
        let rect = Rect {
            monitor: 0,
            x: 1.0,
            y: 1.0,
            width: 5.0,
            height: 5.0,
        };
        assert_eq!(s.shrink(rect), rect);
    }

    #[test]
    fn samples_land_on_a_whole_pixel() {
        let mut s = surface(10, 10, 2.0);
        s.image = Arc::new(RgbaImage::from_pixel(
            10,
            10,
            image::Rgba([230, 25, 94, 255]),
        ));
        let ((x, y), sample) = s.sample(&mut KernelCache::new(), 2.3, 1.8, 0.0);
        // 2.3 logical is image px 4 (4.6 truncated), back to 2.0 logical.
        assert_eq!((x, y), (2.0, 1.5));
        assert_eq!(sample.hex(), "#E6195E");
    }

    /// A 1.5x capture of a black 137 x 89 logical box on white, at logical
    /// (40, 30): its edges fall between device pixels and are antialiased,
    /// as a compositor draws them. Analysed by the real pipeline.
    fn fractional_box() -> Surface {
        let scale = 1.502_343_8_f32;
        let (x0, y0, x1, y1) = (40.0 * scale, 30.0 * scale, 177.0 * scale, 119.0 * scale);
        let overlap = |p: u32, a: f32, b: f32| ((p + 1) as f32).min(b) - (p as f32).max(a);
        let image = RgbaImage::from_fn(330, 240, |x, y| {
            let cover = overlap(x, x0, x1).max(0.0) * overlap(y, y0, y1).max(0.0);
            let v = (255.0 * (1.0 - cover)).round() as u8;
            image::Rgba([v, v, v, 255])
        });
        let analysis = ruler_core::analysis::Analysis::of(
            &image,
            ruler_core::edges::sensitivity_to_thresholds(ruler_core::edges::DEFAULT_SENSITIVITY),
        );
        let mut s = surface(330, 240, scale);
        s.image = Arc::new(image);
        s.edges = Some(analysis.edges);
        s.regions = Some(analysis.regions);
        s
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.05
    }

    #[test]
    fn every_tool_measures_a_fractional_box_exactly() {
        let s = fractional_box();

        let (w, h) = s.rays_at(100.0, 70.0, &[], EDGES).expect("analysed").size();
        assert!(near(w, 137.0) && near(h, 89.0), "crosshair {w} x {h}");

        let c = s.container_at(100.0, 70.0).expect("a container");
        assert!(
            near(c.width, 137.0) && near(c.height, 89.0),
            "container {c:?}"
        );
        assert!(near(c.x, 40.0) && near(c.y, 30.0), "container {c:?}");

        let loose = Rect {
            monitor: 0,
            x: 25.0,
            y: 15.0,
            width: 175.0,
            height: 120.0,
        };
        let r = s.shrink(loose);
        assert!(near(r.width, 137.0) && near(r.height, 89.0), "shrink {r:?}");

        // Corner to corner, as a drag does: both corners snap onto the box.
        let (ax, ay) = s
            .snap(42.0, 32.0, 10.0, &[], EDGES)
            .expect("near the corner");
        let (bx, by) = s
            .snap(175.0, 117.0, 10.0, &[], EDGES)
            .expect("near the corner");
        assert!(
            near(bx - ax, 137.0) && near(by - ay, 89.0),
            "snapped {ax},{ay} -> {bx},{by}"
        );
    }

    // ---- guides --------------------------------------------------------

    fn guide(monitor: usize, orientation: Orientation, position: f32) -> Guide {
        Guide {
            monitor,
            orientation,
            position,
        }
    }

    /// A 2x capture, 20 logical px wide, with a vertical edge at logical
    /// x = 16 (image column 32).
    fn edge_at_16() -> Surface {
        with_column(surface(40, 40, 2.0), 32)
    }

    #[test]
    fn a_ray_stops_at_a_guide_nearer_than_the_edge() {
        let guides = [guide(0, Orientation::Vertical, 12.5)];
        let rays = edge_at_16().rays_at(5.0, 5.0, &guides, EDGES).unwrap();
        assert_eq!(rays.east, 7.5);
    }

    #[test]
    fn an_edge_nearer_than_the_guide_still_stops_the_ray() {
        let guides = [guide(0, Orientation::Vertical, 18.0)];
        let rays = edge_at_16().rays_at(5.0, 5.0, &guides, EDGES).unwrap();
        assert_eq!(rays.east, 11.0);
    }

    #[test]
    fn a_ray_stops_at_guides_on_every_side() {
        let guides = [
            guide(0, Orientation::Vertical, 2.0),
            guide(0, Orientation::Horizontal, 1.5),
            guide(0, Orientation::Horizontal, 9.0),
        ];
        let rays = edge_at_16().rays_at(5.0, 5.0, &guides, EDGES).unwrap();
        assert_eq!((rays.west, rays.north, rays.south), (3.0, 3.5, 4.0));
    }

    #[test]
    fn a_guide_on_another_monitor_does_not_stop_a_ray() {
        let guides = [guide(1, Orientation::Vertical, 12.5)];
        let rays = edge_at_16().rays_at(5.0, 5.0, &guides, EDGES).unwrap();
        assert_eq!(rays.east, 11.0);
    }

    #[test]
    fn a_guide_through_the_cursor_stops_neither_ray() {
        let guides = [guide(0, Orientation::Vertical, 5.0)];
        let rays = edge_at_16().rays_at(5.0, 5.0, &guides, EDGES).unwrap();
        assert_eq!((rays.west, rays.east), (5.0, 11.0));
    }

    #[test]
    fn with_guides_only_a_ray_passes_the_edge_to_the_guide() {
        let guides = [guide(0, Orientation::Vertical, 18.0)];
        let rays = edge_at_16().rays_at(5.0, 5.0, &guides, GUIDES).unwrap();
        assert_eq!(rays.east, 13.0);
    }

    #[test]
    fn with_guides_only_and_no_guide_a_ray_reaches_the_screen_boundary() {
        let rays = edge_at_16().rays_at(5.0, 5.0, &[], GUIDES).unwrap();
        assert_eq!((rays.west, rays.east), (5.0, 15.0));
        assert_eq!((rays.north, rays.south), (5.0, 15.0));
    }

    #[test]
    fn with_guides_only_rays_do_not_wait_for_the_edge_map() {
        let guides = [guide(0, Orientation::Vertical, 8.0)];
        let rays = surface(40, 40, 2.0).rays_at(5.0, 5.0, &guides, GUIDES);
        assert_eq!(rays.map(|r| r.east), Some(3.0));
    }

    #[test]
    fn snapping_catches_a_guide_within_the_radius() {
        let guides = [guide(0, Orientation::Vertical, 3.5)];
        let snapped = surface(40, 40, 2.0).snap(6.0, 5.0, 3.0, &guides, EDGES);
        assert_eq!(snapped, Some((3.5, 5.0)));
    }

    #[test]
    fn snapping_ignores_a_guide_out_of_range() {
        let guides = [guide(0, Orientation::Vertical, 3.5)];
        let snapped = surface(40, 40, 2.0).snap(6.0, 5.0, 2.0, &guides, EDGES);
        assert_eq!(snapped, None);
    }

    #[test]
    fn snapping_catches_a_guide_along_its_own_axis_only() {
        // A horizontal guide at y = 6 pulls y, never x, however near x is.
        let guides = [guide(0, Orientation::Horizontal, 6.0)];
        let snapped = surface(40, 40, 2.0).snap(6.5, 5.0, 3.0, &guides, EDGES);
        assert_eq!(snapped, Some((6.5, 6.0)));
    }

    #[test]
    fn snapping_ignores_a_guide_on_another_monitor() {
        let guides = [guide(1, Orientation::Vertical, 5.5)];
        let snapped = surface(40, 40, 2.0).snap(6.0, 5.0, 3.0, &guides, EDGES);
        assert_eq!(snapped, None);
    }

    #[test]
    fn snapping_takes_an_edge_nearer_than_the_guide() {
        let guides = [guide(0, Orientation::Vertical, 12.0)];
        let snapped = edge_at_16().snap(15.0, 5.0, 4.0, &guides, EDGES);
        assert_eq!(snapped, Some((16.0, 5.0)));
    }

    #[test]
    fn snapping_takes_a_guide_nearer_than_the_edge() {
        let guides = [guide(0, Orientation::Vertical, 14.5)];
        let snapped = edge_at_16().snap(14.0, 5.0, 4.0, &guides, EDGES);
        assert_eq!(snapped, Some((14.5, 5.0)));
    }

    #[test]
    fn at_the_same_distance_snapping_prefers_the_guide_to_the_edge() {
        let guides = [guide(0, Orientation::Vertical, 12.0)];
        let snapped = edge_at_16().snap(14.0, 5.0, 4.0, &guides, EDGES);
        assert_eq!(snapped, Some((12.0, 5.0)));
    }

    #[test]
    fn with_guides_only_snapping_ignores_edges() {
        let s = edge_at_16();
        assert_eq!(s.snap(15.0, 5.0, 4.0, &[], GUIDES), None);
        let guides = [guide(0, Orientation::Vertical, 12.0)];
        assert_eq!(s.snap(15.0, 5.0, 4.0, &guides, GUIDES), Some((12.0, 5.0)));
    }

    // ---- moving annotations ---------------------------------------------

    use ruler_core::geometry::Point;
    use ruler_core::hit::{Corner, End, Side};
    use ruler_core::state::Mode;

    fn at(x: f32, y: f32) -> Point {
        Point { monitor: 0, x, y }
    }

    fn rect(x: f32, y: f32, width: f32, height: f32, measured_to: MeasuredTo) -> Annotation {
        Annotation {
            at: at(x, y),
            kind: AnnotationKind::Rect {
                width,
                height,
                mode: Mode::RectDrag,
                measured_to,
            },
        }
    }

    /// `surface` moving `annotation` by `grip` to `(x, y)`, with a 4 px snap
    /// radius.
    fn moved(
        surface: &Surface,
        annotation: &Annotation,
        grip: Grip,
        (x, y): (f32, f32),
        guides: &[Guide],
        measured_to: MeasuredTo,
    ) -> Option<(Annotation, Grip)> {
        let kernels = &mut KernelCache::new();
        let snapping = Snapping {
            radius: 4.0,
            guides,
            measured_to,
        };
        surface.move_annotation(kernels, annotation, grip, (x, y), &snapping)
    }

    #[test]
    fn a_guide_moved_past_the_screens_edge_stays_on_its_last_pixel() {
        // 20 logical px wide, its last pixel at 19.5.
        let guide = Annotation {
            at: at(3.0, 2.0),
            kind: AnnotationKind::Guide {
                orientation: Orientation::Vertical,
            },
        };
        let grip = Grip::Line(Orientation::Vertical);
        let s = surface(40, 40, 2.0);
        let (moved, _) = moved(&s, &guide, grip, (30.0, -5.0), &[], EDGES).unwrap();
        assert_eq!(moved.at.x, 19.5);
    }

    #[test]
    fn a_rectangle_side_moved_past_the_screens_far_edge_reaches_it() {
        // 20 logical px wide: the right side measures to the outer edge.
        let placed = rect(2.0, 2.0, 4.0, 10.0, EDGES);
        let grip = Grip::Side(Side::Right);
        let s = surface(40, 40, 2.0);
        let (moved, _) = moved(&s, &placed, grip, (30.0, 5.0), &[], EDGES).unwrap();
        assert_eq!(moved, rect(2.0, 2.0, 18.0, 10.0, EDGES));
    }

    #[test]
    fn a_rectangle_side_moved_past_the_screens_edge_stops_at_it() {
        let placed = rect(2.0, 2.0, 4.0, 10.0, EDGES);
        let grip = Grip::Side(Side::Left);
        let s = surface(40, 40, 2.0);
        let (moved, _) = moved(&s, &placed, grip, (-12.0, 5.0), &[], EDGES).unwrap();
        assert_eq!(moved, rect(0.0, 2.0, 6.0, 10.0, EDGES));
    }

    #[test]
    fn a_distance_end_moved_past_the_screens_corner_stops_on_its_last_pixel() {
        let placed = Annotation {
            at: at(2.0, 2.0),
            kind: AnnotationKind::Distance {
                to_x: 5.0,
                to_y: 5.0,
                measured_to: EDGES,
            },
        };
        let s = surface(40, 40, 2.0);
        let grip = Grip::End(End::B);
        let (moved, _) = moved(&s, &placed, grip, (35.0, 26.0), &[], EDGES).unwrap();
        assert!(matches!(
            moved.kind,
            AnnotationKind::Distance {
                to_x: 19.5,
                to_y: 19.5,
                ..
            }
        ));
    }

    #[test]
    fn a_moved_guide_snaps_across_onto_an_edge_running_its_way() {
        let guide = Annotation {
            at: at(3.0, 2.0),
            kind: AnnotationKind::Guide {
                orientation: Orientation::Vertical,
            },
        };
        let grip = Grip::Line(Orientation::Vertical);
        let (moved, _) = moved(&edge_at_16(), &guide, grip, (14.0, 9.0), &[], EDGES).unwrap();
        assert_eq!((moved.at.x, moved.at.y), (16.0, 2.0));
    }

    #[test]
    fn a_moved_guide_snaps_onto_edges_with_shift_too_as_when_placed() {
        let guide = Annotation {
            at: at(3.0, 2.0),
            kind: AnnotationKind::Guide {
                orientation: Orientation::Vertical,
            },
        };
        let grip = Grip::Line(Orientation::Vertical);
        let (moved, _) = moved(&edge_at_16(), &guide, grip, (14.0, 9.0), &[], GUIDES).unwrap();
        assert_eq!(moved.at.x, 16.0);
    }

    #[test]
    fn a_moved_horizontal_guide_ignores_a_vertical_edge() {
        let guide = Annotation {
            at: at(3.0, 2.0),
            kind: AnnotationKind::Guide {
                orientation: Orientation::Horizontal,
            },
        };
        let grip = Grip::Line(Orientation::Horizontal);
        let (moved, _) = moved(&edge_at_16(), &guide, grip, (15.0, 9.0), &[], EDGES).unwrap();
        assert_eq!((moved.at.x, moved.at.y), (3.0, 9.0));
    }

    #[test]
    fn a_moved_rectangle_side_snaps_onto_an_edge_on_its_own_axis() {
        let placed = rect(2.0, 2.0, 4.0, 10.0, EDGES);
        let grip = Grip::Side(Side::Right);
        let (moved, _) = moved(&edge_at_16(), &placed, grip, (14.5, 5.0), &[], EDGES).unwrap();
        assert_eq!(moved, rect(2.0, 2.0, 14.0, 10.0, EDGES));
    }

    #[test]
    fn with_shift_a_moved_rectangle_side_passes_edges_for_a_guide() {
        let placed = rect(2.0, 2.0, 4.0, 10.0, EDGES);
        let guides = [guide(0, Orientation::Vertical, 13.0)];
        let grip = Grip::Side(Side::Right);
        let (moved, _) = moved(&edge_at_16(), &placed, grip, (15.5, 5.0), &guides, GUIDES).unwrap();
        // A rectangle not measured to guides only is not, whatever the move.
        assert_eq!(moved, rect(2.0, 2.0, 11.0, 10.0, EDGES));
    }

    #[test]
    fn a_moved_rectangle_corner_snaps_on_each_axis() {
        let placed = rect(2.0, 2.0, 4.0, 4.0, EDGES);
        let guides = [
            guide(0, Orientation::Vertical, 12.0),
            guide(0, Orientation::Horizontal, 9.0),
        ];
        let grip = Grip::Corner(Corner::BottomRight);
        let (moved, _) = moved(
            &surface(40, 40, 2.0),
            &placed,
            grip,
            (11.0, 8.0),
            &guides,
            EDGES,
        )
        .unwrap();
        assert_eq!(moved, rect(2.0, 2.0, 10.0, 7.0, EDGES));
    }

    #[test]
    fn a_rectangle_side_dragged_past_the_other_turns_over_and_says_so() {
        let placed = rect(2.0, 2.0, 4.0, 10.0, EDGES);
        let grip = Grip::Side(Side::Left);
        let (moved, now) =
            moved(&surface(40, 40, 2.0), &placed, grip, (9.0, 5.0), &[], EDGES).unwrap();
        assert_eq!(moved, rect(6.0, 2.0, 3.0, 10.0, EDGES));
        assert_eq!(now, Grip::Side(Side::Right));
    }

    #[test]
    fn a_moved_distance_end_snaps_as_a_distance_point_does() {
        let placed = Annotation {
            at: at(2.0, 2.0),
            kind: AnnotationKind::Distance {
                to_x: 5.0,
                to_y: 5.0,
                measured_to: EDGES,
            },
        };
        let grip = Grip::End(End::B);
        let (moved, _) = moved(&edge_at_16(), &placed, grip, (14.5, 7.0), &[], EDGES).unwrap();
        assert_eq!((moved.at.x, moved.at.y), (2.0, 2.0));
        assert!(matches!(
            moved.kind,
            AnnotationKind::Distance {
                to_x: 16.0,
                to_y: 7.0,
                ..
            }
        ));
    }

    #[test]
    fn a_moved_crosshair_casts_its_rays_again_where_it_lands() {
        let placed = Annotation {
            at: at(5.0, 5.0),
            kind: AnnotationKind::Crosshair {
                north: 1.0,
                south: 9.0,
                west: 1.0,
                east: 9.0,
                measured_to: EDGES,
            },
        };
        let (moved, _) =
            moved(&edge_at_16(), &placed, Grip::Point, (8.0, 6.0), &[], EDGES).unwrap();
        assert_eq!((moved.at.x, moved.at.y), (8.0, 6.0));
        // Out to the edge at x = 16, and to the screen's boundary elsewhere.
        assert_eq!(
            moved.kind,
            AnnotationKind::Crosshair {
                north: 0.0,
                south: 20.0,
                west: 0.0,
                east: 16.0,
                measured_to: EDGES,
            }
        );
    }

    #[test]
    fn a_crosshair_moved_before_the_edge_map_is_ready_stays() {
        let placed = Annotation {
            at: at(5.0, 5.0),
            kind: AnnotationKind::Crosshair {
                north: 1.0,
                south: 9.0,
                west: 1.0,
                east: 9.0,
                measured_to: EDGES,
            },
        };
        let s = surface(40, 40, 2.0);
        assert_eq!(
            moved(&s, &placed, Grip::Point, (8.0, 6.0), &[], EDGES),
            None
        );
    }

    #[test]
    fn a_moved_colour_sample_samples_again_where_it_lands() {
        // Black on the left half, pink on the right one, at 2x.
        let mut s = surface(10, 10, 2.0);
        s.image = Arc::new(RgbaImage::from_fn(10, 10, |x, _| {
            if x >= 5 {
                image::Rgba([230, 25, 94, 255])
            } else {
                image::Rgba([0, 0, 0, 255])
            }
        }));
        let placed = Annotation {
            at: at(0.5, 0.5),
            kind: AnnotationKind::Color {
                sample: ruler_core::color::Sample::from_rgb(0, 0, 0),
                radius: 0.0,
            },
        };
        let (moved, _) = moved(&s, &placed, Grip::Point, (3.3, 1.8), &[], EDGES).unwrap();
        // On the whole pixel it sampled, as when placed.
        assert_eq!((moved.at.x, moved.at.y), (3.0, 1.5));
        match moved.kind {
            AnnotationKind::Color { sample, radius } => {
                assert_eq!(sample.hex(), "#E6195E");
                assert_eq!(radius, 0.0);
            }
            other => panic!("not a colour: {other:?}"),
        }
    }
}
