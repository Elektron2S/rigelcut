//! Fast workspace diagnostics, independent of toolpath generation.

use std::collections::HashMap;

use crate::geom::{BBox, P};
use crate::model::{Layer, LayerMode, ObjKind, Object, Project, Settings};

#[derive(Debug)]
pub struct OutOfBounds {
    pub object_id: u64,
    /// The original workspace box, so the offending object can be highlighted and edited.
    pub bbox: BBox,
}

#[derive(Debug)]
pub struct OpenCutPath {
    pub object_id: u64,
    pub points: Vec<P>,
}

#[derive(Debug, Default)]
pub struct PreflightReport {
    pub out_of_bounds: Vec<OutOfBounds>,
    pub open_cut_paths: Vec<OpenCutPath>,
    /// Approximate output time, including center-to-center rapids.
    pub seconds: Option<f64>,
}

impl PreflightReport {
    /// `shift` is the planned job translation in bed coordinates, or zero for absolute placement.
    pub fn analyze(project: &Project, settings: &Settings, shift: P) -> Self {
        let mut report = Self::default();
        let bed = BBox {
            min: P::default(),
            max: P::new(settings.bed_width, settings.bed_height),
        };
        let mut by_layer: HashMap<u32, Vec<&Object>> = HashMap::new();
        for object in &project.objects {
            by_layer.entry(object.layer).or_default().push(object);
        }
        let mut previous: Option<P> = None;
        for layer in project.layers.iter().filter(|layer| layer.output) {
            let Some(objects) = by_layer.remove(&layer.id) else {
                continue;
            };
            for object in objects {
                if (layer.mode == LayerMode::Image) != matches!(object.kind, ObjKind::Image(_)) {
                    continue;
                }
                let bbox = object.output_bbox();
                if bbox.is_empty() {
                    continue;
                }
                if !bed.contains_box(&bbox.translated(shift)) {
                    report.out_of_bounds.push(OutOfBounds {
                        object_id: object.id,
                        bbox,
                    });
                }
                let distance = output_distance(object, layer, bbox, &mut report.open_cut_paths);
                let seconds =
                    travel_seconds(distance, layer.speed) * f64::from(layer.passes.max(1));
                if seconds > 0.0 && seconds.is_finite() {
                    let center = bbox.center();
                    let rapid = previous.map_or(0.0, |from| {
                        travel_seconds(from.dist(center), settings.travel_speed)
                    });
                    *report.seconds.get_or_insert(0.0) += seconds + rapid;
                    previous = Some(center);
                }
            }
        }
        report
    }
}

fn travel_seconds(distance: f64, speed: f64) -> f64 {
    if speed.is_finite() && speed > 0.0 && distance.is_finite() {
        distance / speed * 60.0
    } else {
        0.0
    }
}

fn output_distance(
    object: &Object,
    layer: &Layer,
    bbox: BBox,
    open_cut_paths: &mut Vec<OpenCutPath>,
) -> f64 {
    match (layer.mode, &object.kind) {
        (LayerMode::Line | LayerMode::Mark, ObjKind::Vector(paths)) => paths
            .iter()
            .filter(|path| path.pts.len() >= 2)
            .map(|path| {
                let mut points = path.pts.iter().map(|&p| object.transform.apply(p));
                let first = points.next().expect("path has at least two points");
                let mut last = first;
                let mut length = 0.0;
                let mut open_points =
                    (layer.mode == LayerMode::Line && !path.closed).then(|| vec![first]);
                for point in points {
                    length += last.dist(point);
                    last = point;
                    if let Some(points) = &mut open_points {
                        points.push(point);
                    }
                }
                if let Some(points) = open_points {
                    open_cut_paths.push(OpenCutPath {
                        object_id: object.id,
                        points,
                    });
                }
                if path.closed {
                    length += last.dist(first);
                }
                length
            })
            .sum(),
        (LayerMode::Fill, ObjKind::Vector(paths))
            if paths.iter().any(|path| path.pts.len() >= 3) =>
        {
            let scans = if layer.crosshatch { 2.0 } else { 1.0 };
            bbox.width() * bbox.height() / layer.interval * scans
        }
        (LayerMode::Image, ObjKind::Image(image)) => {
            let area = if image.clip.is_some() {
                bbox.width() * bbox.height()
            } else {
                let t = object.transform;
                (t.a * t.d - t.b * t.c).abs()
            };
            area / layer.interval
        }
        _ => 0.0,
    }
    .max(0.0)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::geom::Affine;
    use crate::model::{PathData, RasterImage};

    fn vector(id: u64, layer: u32, transform: Affine, pts: &[(f64, f64)], closed: bool) -> Object {
        Object {
            id,
            layer,
            transform,
            kind: ObjKind::Vector(vec![PathData {
                pts: pts.iter().map(|&(x, y)| P::new(x, y)).collect(),
                closed,
            }]),
            nonzero_fill: false,
            link_base: None,
        }
    }

    #[test]
    fn flags_world_bounds_and_only_enabled_open_cut_subpaths() {
        let mut cut = Layer::with_mode(1, [0, 0, 0], LayerMode::Line);
        cut.visible = false;
        let mut disabled = Layer::with_mode(5, [0, 0, 0], LayerMode::Line);
        disabled.output = false;
        let mut project = Project {
            layers: vec![
                cut,
                Layer::with_mode(2, [0, 0, 0], LayerMode::Mark),
                Layer::with_mode(3, [0, 0, 0], LayerMode::Fill),
                Layer::with_mode(4, [0, 0, 0], LayerMode::Image),
                disabled,
            ],
            ..Project::default()
        };
        let settings = Settings {
            bed_width: 20.0,
            bed_height: 20.0,
            ..Settings::default()
        };
        let points = &[(0.0, 0.0), (2.0, 3.0), (4.0, 0.0)];
        project.objects = (1..=5)
            .map(|id| {
                vector(
                    u64::from(id),
                    id,
                    Affine::translate(if id == 1 || id == 5 { 18.0 } else { 0.0 }, 0.0),
                    points,
                    false,
                )
            })
            .collect();
        let ObjKind::Vector(paths) = &mut project.objects[0].kind else {
            unreachable!()
        };
        paths.extend([
            PathData {
                pts: vec![P::default()],
                closed: false,
            },
            PathData {
                pts: vec![P::default(), P::new(2.0, 0.0)],
                closed: false,
            },
        ]);
        project
            .objects
            .push(vector(6, 1, Affine::translate(16.0, 0.0), points, true));
        project
            .objects
            .push(vector(7, 1, Affine::IDENTITY, &[], false));
        let report = PreflightReport::analyze(&project, &settings, P::default());
        assert_eq!(
            report
                .out_of_bounds
                .iter()
                .map(|issue| issue.object_id)
                .collect::<Vec<_>>(),
            [1]
        );
        assert_eq!(report.out_of_bounds[0].bbox.min, P::new(18.0, 0.0));
        assert_eq!(report.out_of_bounds[0].bbox.max, P::new(22.0, 3.0));
        assert_eq!(report.open_cut_paths.len(), 2);
        assert!(
            report
                .open_cut_paths
                .iter()
                .all(|issue| issue.object_id == 1)
        );
        assert_eq!(
            report.open_cut_paths[0].points,
            [P::new(18.0, 0.0), P::new(20.0, 3.0), P::new(22.0, 0.0)]
        );
    }

    #[test]
    fn estimates_transformed_length_fill_image_passes_and_rapids() {
        let layer = |id, mode| Layer {
            speed: 60.0,
            passes: 2,
            interval: 1.0,
            ..Layer::with_mode(id, [0, 0, 0], mode)
        };
        let project = Project {
            layers: vec![
                layer(1, LayerMode::Line),
                layer(2, LayerMode::Mark),
                Layer {
                    crosshatch: true,
                    ..layer(3, LayerMode::Fill)
                },
                layer(4, LayerMode::Image),
            ],
            objects: vec![
                // Transformed triangle: lengths 3 + 4 + 5, including the closing segment.
                vector(
                    1,
                    1,
                    Affine::scale(3.0, 4.0),
                    &[(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)],
                    true,
                ),
                vector(
                    2,
                    2,
                    Affine::translate(4.5, 2.0),
                    &[(0.0, 0.0), (2.0, 0.0)],
                    false,
                ),
                vector(
                    3,
                    3,
                    Affine::translate(8.5, 1.0),
                    &[(0.0, 0.0), (2.0, 0.0), (2.0, 2.0)],
                    true,
                ),
                Object {
                    id: 4,
                    layer: 4,
                    transform: Affine {
                        a: 0.0,
                        b: 4.0,
                        c: -2.0,
                        d: 1.0,
                        e: 14.5,
                        f: -0.5,
                    },
                    kind: ObjKind::Image(Arc::new(RasterImage::new(1, 1, vec![0]))),
                    nonzero_fill: false,
                    link_base: None,
                },
            ],
            ..Project::default()
        };
        let settings = Settings {
            travel_speed: 120.0,
            ..Settings::default()
        };
        let report = PreflightReport::analyze(&project, &settings, P::default());
        assert_eq!(report.seconds, Some(24.0 + 4.0 + 16.0 + 16.0 + 6.0));
    }

    #[test]
    fn flags_a_closed_design_that_lands_outside_the_bed() {
        use crate::model::{MachineOrigin, StartFrom};

        let settings = Settings {
            bed_width: 20.0,
            bed_height: 20.0,
            start_from: StartFrom::CurrentPosition,
            machine_origin: MachineOrigin::TopRight,
            ..Settings::default()
        };
        let project = Project {
            layers: vec![Layer::with_mode(1, [0, 0, 0], LayerMode::Line)],
            objects: vec![vector(
                1,
                1,
                Affine::IDENTITY,
                &[(2.0, 2.0), (5.0, 2.0), (5.0, 5.0)],
                true,
            )],
            ..Project::default()
        };
        assert!(
            PreflightReport::analyze(&project, &settings, P::default())
                .out_of_bounds
                .is_empty()
        );
        let offset = crate::gcode::placement_offset(
            &project.output_bbox(),
            settings.start_anchor,
            P::new(1.0, 18.0),
            &settings,
        );
        let (x, y) = settings.machine_origin.jog_vector(offset.x, offset.y);
        let shifted = PreflightReport::analyze(&project, &settings, P::new(x, y));
        assert!(shifted.open_cut_paths.is_empty());
        assert_eq!(shifted.out_of_bounds.len(), 1);
        assert_eq!(shifted.out_of_bounds[0].object_id, 1);
        assert_eq!(shifted.out_of_bounds[0].bbox.max, P::new(5.0, 5.0));
    }

    #[test]
    fn clipped_image_uses_only_its_visible_bounds_and_area() {
        let layer = Layer {
            speed: 60.0,
            interval: 1.0,
            ..Layer::with_mode(1, [0, 0, 0], LayerMode::Image)
        };
        let mut image = RasterImage::new(1, 1, vec![0]);
        image.clip = Some(vec![vec![
            P::new(0.5, 0.0),
            P::new(1.0, 0.0),
            P::new(1.0, 0.5),
            P::new(0.5, 0.5),
        ]]);
        let project = Project {
            layers: vec![layer],
            objects: vec![Object {
                id: 1,
                layer: 1,
                transform: Affine {
                    e: -10.0,
                    f: 5.0,
                    ..Affine::scale(20.0, 10.0)
                },
                kind: ObjKind::Image(Arc::new(image)),
                nonzero_fill: false,
                link_base: None,
            }],
            ..Project::default()
        };
        assert!(project.objects[0].bbox().min.x < 0.0);
        let report = PreflightReport::analyze(&project, &Settings::default(), P::default());
        assert!(report.out_of_bounds.is_empty());
        assert_eq!(report.seconds, Some(50.0));
    }

    #[test]
    fn incompatible_objects_do_not_warn_or_add_burn_time() {
        let project = Project {
            layers: vec![
                Layer::with_mode(1, [0, 0, 0], LayerMode::Line),
                Layer::with_mode(2, [0, 0, 0], LayerMode::Image),
            ],
            objects: vec![
                Object {
                    id: 1,
                    layer: 1,
                    transform: Affine::translate(-20.0, 0.0),
                    kind: ObjKind::Image(Arc::new(RasterImage::new(1, 1, vec![0]))),
                    nonzero_fill: false,
                    link_base: None,
                },
                vector(
                    2,
                    2,
                    Affine::translate(-20.0, 0.0),
                    &[(0.0, 0.0), (5.0, 0.0)],
                    false,
                ),
            ],
            ..Project::default()
        };
        let report = PreflightReport::analyze(&project, &Settings::default(), P::default());
        assert!(report.out_of_bounds.is_empty());
        assert!(report.open_cut_paths.is_empty());
        assert_eq!(report.seconds, None);
    }

    #[test]
    fn empty_and_invalid_output_have_no_duration() {
        let settings = Settings::default();
        let empty = PreflightReport::analyze(&Project::default(), &settings, P::default());
        assert!(
            empty.seconds.is_none()
                && empty.open_cut_paths.is_empty()
                && empty.out_of_bounds.is_empty()
        );
        let project = Project {
            layers: vec![
                Layer {
                    speed: 0.0,
                    ..Layer::with_mode(1, [0, 0, 0], LayerMode::Line)
                },
                Layer {
                    interval: 0.0,
                    ..Layer::with_mode(2, [0, 0, 0], LayerMode::Fill)
                },
            ],
            objects: vec![
                vector(1, 1, Affine::IDENTITY, &[(0.0, 0.0), (5.0, 0.0)], false),
                vector(
                    2,
                    2,
                    Affine::IDENTITY,
                    &[(0.0, 0.0), (5.0, 0.0), (5.0, 5.0)],
                    true,
                ),
            ],
            ..Project::default()
        };
        let report = PreflightReport::analyze(&project, &settings, P::default());
        assert_eq!(report.seconds, None);
        assert_eq!(report.open_cut_paths.len(), 1);
    }
}
