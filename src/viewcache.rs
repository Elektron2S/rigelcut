//! Per-frame geometry cache for the canvas.
//!
//! The canvas used to recompute every object's bounding box, the output bounding box and the
//! convex-hull frame outline on every frame. That is O(vertices) work (tens of milliseconds
//! for big SVG imports) repeated 60 times a second. [GeomCache] keeps those results and
//! recomputes them only when the project geometry actually changed.
//!
//! The cache key is a cheap fingerprint (O(objects), no vertex walk) of the project revision
//! counter plus every object's id / layer / transform / geometry identity and every layer's
//! output / visible flags. Including the transforms means a live drag, which moves objects
//! without bumping the revision counter, still invalidates the cache.

use std::collections::HashMap;

use crate::gcode;
use crate::geom::{BBox, P};
use crate::model::{FrameShape, ObjKind, Project};

#[derive(Default)]
pub struct GeomCache {
    key: Option<u64>,
    bboxes: Vec<BBox>,
    output_bbox: Option<BBox>,
    outlines: HashMap<FrameShape, Vec<P>>,
    /// Number of times the cache was rebuilt (for tests and diagnostics).
    pub rebuilds: u64,
}

impl GeomCache {
    /// Make the cache describe the current project. Returns true when it was rebuilt.
    pub fn refresh(&mut self, project: &Project, rev: u64) -> bool {
        let key = fingerprint(project, rev);
        if self.key == Some(key) && self.bboxes.len() == project.objects.len() {
            return false;
        }
        self.key = Some(key);
        self.bboxes = project.objects.iter().map(|o| o.bbox()).collect();
        self.output_bbox = None;
        self.outlines.clear();
        self.rebuilds += 1;
        true
    }

    /// World bounding box of the object at index `idx` (as of the last [Self::refresh]).
    pub fn object_bbox(&self, idx: usize) -> Option<&BBox> {
        self.bboxes.get(idx)
    }

    /// Bounding box of everything that will be output (cached).
    pub fn output_bbox(&mut self, project: &Project) -> BBox {
        *self.output_bbox.get_or_insert_with(|| project.output_bbox())
    }

    /// Compute (once per cache generation) the frame outline for `shape`.
    pub fn ensure_outline(&mut self, project: &Project, shape: FrameShape) {
        self.outlines.entry(shape).or_insert_with(|| gcode::frame_outline(project, shape));
    }

    /// The outline computed by [Self::ensure_outline] (empty when it has not been computed).
    pub fn outline(&self, shape: FrameShape) -> &[P] {
        self.outlines.get(&shape).map_or(&[], |v| v.as_slice())
    }
}

/// True when `bb` overlaps the world-space viewport `view` (touching counts).
/// Empty boxes (objects without geometry) are never visible.
pub fn bbox_visible(view: &BBox, bb: &BBox) -> bool {
    !bb.is_empty() && bb.max.x >= view.min.x && bb.min.x <= view.max.x && bb.max.y >= view.min.y && bb.min.y <= view.max.y
}

#[inline]
fn mix(h: u64, w: u64) -> u64 {
    (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95)
}

fn fingerprint(project: &Project, rev: u64) -> u64 {
    let mut h = mix(0, rev);
    for l in &project.layers {
        h = mix(h, u64::from(l.id) | u64::from(l.output) << 32 | u64::from(l.visible) << 33);
    }
    for o in &project.objects {
        h = mix(h, o.id);
        h = mix(h, u64::from(o.layer));
        let t = &o.transform;
        for v in [t.a, t.b, t.c, t.d, t.e, t.f] {
            h = mix(h, v.to_bits());
        }
        match &o.kind {
            ObjKind::Vector(paths) => {
                h = mix(h, paths.as_ptr() as usize as u64);
                h = mix(h, paths.len() as u64);
                if let Some(p) = paths.first() {
                    h = mix(h, p.pts.len() as u64);
                }
            }
            ObjKind::Image(img) => h = mix(h, std::sync::Arc::as_ptr(img) as usize as u64),
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Affine;
    use crate::model::{Layer, LayerMode, Object, PathData};

    fn square(id: u64, layer: u32, x: f64, y: f64) -> Object {
        let pts = vec![P::new(x, y), P::new(x + 10.0, y), P::new(x + 10.0, y + 10.0), P::new(x, y + 10.0)];
        Object { id, layer, transform: Affine::IDENTITY, kind: ObjKind::Vector(vec![PathData { pts, closed: true }]), nonzero_fill: false, link_base: None }
    }

    fn project() -> Project {
        let mut p = Project::default();
        p.layers.push(Layer::with_mode(0, [0, 0, 0], LayerMode::Line));
        p.objects.push(square(1, 0, 0.0, 0.0));
        p.objects.push(square(2, 0, 100.0, 100.0));
        p
    }

    #[test]
    fn cache_hits_when_nothing_changed() {
        let p = project();
        let mut c = GeomCache::default();
        assert!(c.refresh(&p, 1));
        for _ in 0..50 {
            assert!(!c.refresh(&p, 1));
        }
        assert_eq!(c.rebuilds, 1);
        assert_eq!(c.object_bbox(1).unwrap().max, P::new(110.0, 110.0));
        assert_eq!(c.output_bbox(&p), p.output_bbox());
    }

    #[test]
    fn rev_bump_invalidates() {
        let p = project();
        let mut c = GeomCache::default();
        c.refresh(&p, 1);
        assert!(c.refresh(&p, 2));
        assert_eq!(c.rebuilds, 2);
    }

    #[test]
    fn live_drag_without_rev_bump_invalidates() {
        let mut p = project();
        let mut c = GeomCache::default();
        c.refresh(&p, 1);
        assert_eq!(c.output_bbox(&p).max, P::new(110.0, 110.0));
        p.objects[1].transform = Affine::translate(50.0, 0.0);
        assert!(c.refresh(&p, 1), "moving an object must invalidate even if rev did not change");
        assert_eq!(c.output_bbox(&p).max, P::new(160.0, 110.0));
        assert_eq!(c.object_bbox(1).unwrap().min.x, 150.0);
    }

    #[test]
    fn layer_output_toggle_and_object_changes_invalidate() {
        let mut p = project();
        let mut c = GeomCache::default();
        c.refresh(&p, 1);
        assert!(!c.output_bbox(&p).is_empty());
        p.layers[0].output = false;
        assert!(c.refresh(&p, 1));
        assert!(c.output_bbox(&p).is_empty());
        p.layers[0].output = true;
        assert!(c.refresh(&p, 1));
        p.objects.pop();
        assert!(c.refresh(&p, 1));
        assert_eq!(c.output_bbox(&p).max, P::new(10.0, 10.0));
        assert_eq!(c.object_bbox(1), None);
    }

    #[test]
    fn hull_is_cached_per_shape_and_dropped_on_invalidation() {
        let mut p = project();
        let mut c = GeomCache::default();
        c.refresh(&p, 1);
        assert!(c.outline(FrameShape::Hull).is_empty());
        c.ensure_outline(&p, FrameShape::Hull);
        c.ensure_outline(&p, FrameShape::Box);
        let hull = c.outline(FrameShape::Hull).to_vec();
        assert_eq!(hull, gcode::frame_outline(&p, FrameShape::Hull));
        assert_eq!(c.outline(FrameShape::Box), gcode::frame_outline(&p, FrameShape::Box).as_slice());
        assert_ne!(c.outline(FrameShape::Hull).len(), c.outline(FrameShape::Box).len());
        // unchanged project: the very same allocation is served again
        let ptr = c.outline(FrameShape::Hull).as_ptr();
        c.refresh(&p, 1);
        c.ensure_outline(&p, FrameShape::Hull);
        assert_eq!(c.outline(FrameShape::Hull).as_ptr(), ptr);
        // changed project: outline recomputed
        p.objects[0].transform = Affine::translate(-20.0, -20.0);
        c.refresh(&p, 1);
        assert!(c.outline(FrameShape::Hull).is_empty());
        c.ensure_outline(&p, FrameShape::Hull);
        assert_eq!(c.outline(FrameShape::Hull), gcode::frame_outline(&p, FrameShape::Hull).as_slice());
        assert_ne!(c.outline(FrameShape::Hull), hull.as_slice());
    }

    fn bb(x0: f64, y0: f64, x1: f64, y1: f64) -> BBox {
        BBox { min: P::new(x0, y0), max: P::new(x1, y1) }
    }

    #[test]
    fn culling_keeps_overlapping_and_drops_offscreen() {
        let view = bb(0.0, 0.0, 100.0, 100.0);
        assert!(bbox_visible(&view, &bb(10.0, 10.0, 20.0, 20.0)));
        assert!(bbox_visible(&view, &bb(-50.0, -50.0, 150.0, 150.0)), "object larger than the view");
        assert!(bbox_visible(&view, &bb(90.0, 90.0, 120.0, 120.0)), "partially visible");
        assert!(bbox_visible(&view, &bb(100.0, 0.0, 110.0, 5.0)), "touching edge");
        assert!(!bbox_visible(&view, &bb(101.0, 0.0, 110.0, 5.0)));
        assert!(!bbox_visible(&view, &bb(0.0, -20.0, 50.0, -1.0)));
        assert!(!bbox_visible(&view, &BBox::empty()));
    }

    #[test]
    fn culling_with_cached_boxes() {
        let p = project();
        let mut c = GeomCache::default();
        c.refresh(&p, 1);
        let view = bb(-5.0, -5.0, 50.0, 50.0);
        let visible: Vec<u64> = p.objects.iter().enumerate().filter(|(i, _)| bbox_visible(&view, c.object_bbox(*i).unwrap())).map(|(_, o)| o.id).collect();
        assert_eq!(visible, vec![1]);
    }
}
