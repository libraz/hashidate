//! `rig/hand-geometry.ts`: the hand hierarchy captured once at bind, evaluated without live bones.
//!
//! A captured path refers to its finger point and its contact segment ends by their index in
//! `points`, where the TS holds the path objects themselves. The module scratch of the TS is
//! written before it is read in every call, so it is local here.

use super::finger_axes::FingerAxes;
use super::hands::{FingerSpec, compose_finger_rotation};
use crate::anatomy::joints::JointTable;
use crate::anatomy::strain::finger_curl;
use crate::math::{Mat3, Mat4, Quat, Vec3};
use crate::profile::{ArmSlot, BoneSlot, Finger, Profile, Side};
use crate::scene::graph::{Graph, NO_NODE, flag};

/// The virtual fingertip carries this much of the final bone past the last joint.
pub const FINGER_TIP_EXTENSION: f64 = 0.75;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FingerJointPath {
    pub position: Vec3,
    pub rest: Quat,
    pub scale: Vec3,
    pub curl_axis: Option<Vec3>,
    pub splay_axis: Option<Vec3>,
    pub joint_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FingerPointPath {
    pub finger: Finger,
    pub joint_index: usize,
    pub tip: bool,
    pub nodes: Option<Vec<FingerJointPath>>,
    pub previous_point: Option<usize>,
    pub last_point: Option<usize>,
}

/// Captured hand hierarchy in the hand bone's local coordinate frame.
#[derive(Clone, Debug, PartialEq)]
pub struct HandGeometryCalibration {
    /// Absent on legacy collision-only calibrations; contacts require an explicit capture.
    pub hand_present: Option<bool>,
    pub metric_scale: f64,
    pub joints: JointTable,
    pub points: Vec<FingerPointPath>,
}

/// A point on one finger, with a stable identity across samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandGeometryPoint {
    pub finger: Finger,
    pub joint_index: usize,
    pub tip: bool,
    pub position: Vec3,
}

/// Reusable result buffer; create once per calibration with [`make_hand_geometry_sample`].
#[derive(Clone, Debug, PartialEq)]
pub struct HandGeometrySample {
    pub points: Vec<HandGeometryPoint>,
}

// hand-geometry.ts pathFromHand
//
// A chain bone outside the table never reaches the hand, as an outside bone does not in TS.
fn path_from_hand(graph: &Graph, hand: u32, target: u32) -> Option<Vec<u32>> {
    if target == NO_NODE {
        return None;
    }
    let mut path = Vec::new();
    let mut node = Some(target);
    while let Some(n) = node
        && n != hand
    {
        path.insert(0, n);
        node = graph.parent_of(n);
    }
    (node == Some(hand)).then_some(path)
}

// hand-geometry.ts captureHandGeometry
//
// Capture the resolved hand hierarchy once, while the avatar is in its bind pose.
// `metricScale` is the hand's uniform world scale: it is applied once to the
// hand-bone-local points, so a .01 armature and a unit-scale armature agree in metres.
//
// `rest` is the TS `rest.get(bone)`: `None` where the map has no entry.
pub fn capture_hand_geometry(
    profile: &Profile,
    graph: &Graph,
    side: Side,
    rest: &dyn Fn(u32) -> Option<Quat>,
    axes: &FingerAxes,
    joints: &JointTable,
    metric_scale: f64,
) -> HandGeometryCalibration {
    let mut points = Vec::new();
    let hand = profile.bone(BoneSlot::arm(ArmSlot::Hand, side));

    if let Some(hand) = hand {
        for finger in Finger::ALL {
            let chain = profile.finger(finger, side);
            if chain.is_empty() {
                continue;
            }

            let mut finger_point_indices = Vec::new();
            let chains: Vec<Option<Vec<u32>>> = chain
                .iter()
                .map(|&bone| path_from_hand(graph, hand, bone))
                .collect();
            if chains.iter().any(Option::is_none) {
                continue;
            }

            for (joint_index, path) in chains.iter().enumerate() {
                let path = path.as_ref().expect("checked above");
                let nodes = path
                    .iter()
                    .map(|&node| {
                        let is_bone = graph.flags[node as usize] & flag::BONE != 0;
                        let index = if is_bone {
                            chain.iter().position(|&b| b == node)
                        } else {
                            None
                        };
                        let curl_axis = if is_bone { axes.axis(node) } else { None };
                        let splay_axis = if index == Some(0) && is_bone {
                            axes.splay_axis(node)
                        } else {
                            None
                        };
                        FingerJointPath {
                            position: graph.local_position(node),
                            rest: if is_bone {
                                rest(node).unwrap_or_else(|| graph.local_quaternion(node))
                            } else {
                                graph.local_quaternion(node)
                            },
                            scale: graph.local_scale(node),
                            curl_axis: curl_axis.copied(),
                            splay_axis: splay_axis.copied(),
                            joint_index: index,
                        }
                    })
                    .collect();
                finger_point_indices.push(points.len());
                points.push(FingerPointPath {
                    finger,
                    joint_index,
                    tip: false,
                    nodes: Some(nodes),
                    previous_point: None,
                    last_point: None,
                });
            }

            if chain.len() >= 2 {
                points.push(FingerPointPath {
                    finger,
                    joint_index: chain.len() - 1,
                    tip: true,
                    nodes: None,
                    previous_point: Some(finger_point_indices[chain.len() - 2]),
                    last_point: Some(finger_point_indices[chain.len() - 1]),
                });
            }
        }
    }

    HandGeometryCalibration {
        hand_present: Some(hand.is_some()),
        metric_scale,
        joints: joints.clone(),
        points,
    }
}

// hand-geometry.ts makeHandGeometrySample
//
// Create a result buffer with identities and vectors stable across every sample.
pub fn make_hand_geometry_sample(calibration: &HandGeometryCalibration) -> HandGeometrySample {
    HandGeometrySample {
        points: calibration
            .points
            .iter()
            .map(|path| HandGeometryPoint {
                finger: path.finger,
                joint_index: path.joint_index,
                tip: path.tip,
                position: Vec3::default(),
            })
            .collect(),
    }
}

// hand-geometry.ts sampleHandGeometry
//
// Evaluate finger joints and virtual tips from captured rest geometry only.
// The sample never reads or writes the avatar's live bones or any pose history.
pub fn sample_hand_geometry<'s>(
    calibration: &HandGeometryCalibration,
    curls: &FingerSpec,
    spread: &FingerSpec,
    out: &'s mut HandGeometrySample,
) -> &'s mut HandGeometrySample {
    assert!(
        out.points.len() == calibration.points.len(),
        "hand geometry sample buffer was created for a different calibration"
    );

    let mut path_matrix = Mat4::default();
    let points = &calibration.points;
    for (output_index, path) in points.iter().enumerate() {
        let output = &out.points[output_index];
        assert!(
            output.finger == path.finger
                && output.joint_index == path.joint_index
                && output.tip == path.tip,
            "hand geometry sample buffer identities do not match the calibration"
        );

        if path.tip {
            let previous =
                out.points[path.previous_point.expect("a tip's previous point")].position;
            let last = out.points[path.last_point.expect("a tip's last point")].position;
            let mut tip_delta = Vec3::default();
            tip_delta.sub_vectors(&last, &previous);
            let mut position = last;
            position.add_scaled_vector(&tip_delta, FINGER_TIP_EXTENSION);
            out.points[output_index].position = position;
            continue;
        }

        evaluate_finger_path(calibration, path, curls, spread, &mut path_matrix);
        let mut position = Vec3::default();
        position
            .set_from_matrix_position(&path_matrix)
            .multiply_scalar(calibration.metric_scale);
        out.points[output_index].position.copy(&position);
    }
    out
}

// hand-geometry.ts evaluateFingerPath
//
// Compose the same captured hierarchy for collision points and contact landmarks.
fn evaluate_finger_path(
    calibration: &HandGeometryCalibration,
    path: &FingerPointPath,
    curls: &FingerSpec,
    spread: &FingerSpec,
    out: &mut Mat4,
) {
    out.identity();
    let mut local_quaternion = Quat::default();
    let mut local_matrix = Mat4::default();
    let mut rotation_scratch = Quat::default();
    for node in path.nodes.as_deref().unwrap_or(&[]) {
        let joint_index = node.joint_index;
        let amount = match joint_index {
            None => 0.0,
            Some(_) => curls[path.finger as usize].unwrap_or(0.0),
        };
        let node_joints = if path.finger == Finger::Thumb {
            &calibration.joints.thumb
        } else {
            &calibration.joints.finger
        };
        if let Some(curl_axis) = &node.curl_axis {
            compose_finger_rotation(
                &mut local_quaternion,
                &node.rest,
                curl_axis,
                // An index the TS leaves undefined reads the distal row.
                finger_curl(node_joints, joint_index.unwrap_or(2), amount),
                node.splay_axis.as_ref(),
                if joint_index == Some(0) {
                    spread[path.finger as usize].unwrap_or(0.0)
                } else {
                    0.0
                },
                None,
                0.0,
                &mut rotation_scratch,
            );
        } else {
            local_quaternion.copy(&node.rest);
        }
        local_matrix.compose(&node.position, &local_quaternion, &node.scale);
        out.multiply(&local_matrix);
    }
}

/// `HandContact['surface']`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContactSurface {
    Center,
    Pad,
    Back,
}

/// The palm contact's `region`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PalmRegion {
    Heel,
    Center,
}

/// `HandContact`: an internal procedural contact landmark; never part of the motion wire format.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HandContact {
    Palm {
        region: PalmRegion,
        surface: Option<ContactSurface>,
    },
    Finger {
        finger: Finger,
        /// Real joint-to-joint segment: 0 joins joints 0–1, 1 joins joints 1–2.
        segment: u8,
        fraction: f64,
        surface: Option<ContactSurface>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactSegment {
    pub finger: Finger,
    pub segment: u8,
    /// Index of the segment's start in the geometry's `points`.
    pub start: usize,
    /// Index of the segment's end in the geometry's `points`.
    pub end: usize,
    pub normal: Option<Vec3>,
}

/// Captured contact geometry in metric hand-bone coordinates, without live bones.
#[derive(Clone, Debug, PartialEq)]
pub struct HandContactCalibration {
    pub geometry: HandGeometryCalibration,
    pub palm_normal: Option<Vec3>,
    pub palm_center: Option<Vec3>,
    pub segments: Vec<ContactSegment>,
}

// hand-geometry.ts finiteVector
fn finite_vector(value: &Vec3) -> bool {
    value.x.is_finite() && value.y.is_finite() && value.z.is_finite()
}

// hand-geometry.ts captureHandContactGeometry
//
// Capture normals and palm landmarks from the existing bind hierarchy.
pub fn capture_hand_contact_geometry(
    geometry: &HandGeometryCalibration,
    palm_local: &Vec3,
) -> HandContactCalibration {
    let palm_normal = (finite_vector(palm_local) && palm_local.length_sq() > 0.0).then(|| {
        let mut n = *palm_local;
        n.normalize();
        n
    });
    let mut segments = Vec::new();
    let mut palm_center = (geometry.hand_present == Some(true)).then(Vec3::default);
    let mut contact_start = Mat4::default();
    let mut contact_end = Mat4::default();
    let mut contact_linear = Mat3::default();
    let mut contact_point = Vec3::default();
    let mut contact_normal = Vec3::default();
    let mut contact_tangent = Vec3::default();
    for finger in Finger::ALL {
        let real = |joint: usize| {
            geometry
                .points
                .iter()
                .position(|p| p.finger == finger && !p.tip && p.joint_index == joint)
        };
        if finger != Finger::Thumb && palm_center.is_some() {
            match real(0) {
                None => palm_center = None,
                Some(mcp) => {
                    evaluate_finger_path(
                        geometry,
                        &geometry.points[mcp],
                        &EMPTY_CONTROLS,
                        &EMPTY_CONTROLS,
                        &mut contact_start,
                    );
                    if let Some(center) = palm_center.as_mut() {
                        center.add(
                            contact_point
                                .set_from_matrix_position(&contact_start)
                                .multiply_scalar(geometry.metric_scale),
                        );
                    }
                }
            }
        }
        for segment in [0u8, 1] {
            let (Some(start), Some(end)) = (real(segment as usize), real(segment as usize + 1))
            else {
                continue;
            };
            evaluate_finger_path(
                geometry,
                &geometry.points[start],
                &EMPTY_CONTROLS,
                &EMPTY_CONTROLS,
                &mut contact_start,
            );
            evaluate_finger_path(
                geometry,
                &geometry.points[end],
                &EMPTY_CONTROLS,
                &EMPTY_CONTROLS,
                &mut contact_end,
            );
            contact_tangent
                .set_from_matrix_position(&contact_end)
                .sub(contact_point.set_from_matrix_position(&contact_start));
            let mut normal = None;
            contact_linear.set_from_matrix4(&contact_start);
            if let Some(palm_normal) = &palm_normal
                && finite_vector(&contact_tangent)
                && contact_tangent.length_sq() > 0.0
                && contact_linear.determinant().is_finite()
                && contact_linear.determinant() != 0.0
            {
                contact_tangent.normalize();
                contact_normal
                    .copy(palm_normal)
                    .add_scaled_vector(&contact_tangent, -palm_normal.dot(&contact_tangent));
                if finite_vector(&contact_normal) && contact_normal.length_sq() > 0.0 {
                    // A normal is a covector: bind transpose stores it in the segment carrier.
                    normal = Some(
                        *contact_normal
                            .normalize()
                            .apply_matrix3(contact_linear.transpose()),
                    );
                }
            }
            segments.push(ContactSegment {
                finger,
                segment,
                start,
                end,
                normal,
            });
        }
    }
    // Halfway from the hand origin to the mean of the four non-thumb MCPs.
    if let Some(center) = palm_center.as_mut() {
        center.multiply_scalar(1.0 / 8.0);
    }
    HandContactCalibration {
        geometry: geometry.clone(),
        palm_normal,
        palm_center,
        segments,
    }
}

const EMPTY_CONTROLS: FingerSpec = [None; 5];

// hand-geometry.ts sampleHandContact
//
// Evaluate a contact proxy, leaving out unchanged for unsupported or invalid selectors.
pub fn sample_hand_contact(
    calibration: &HandContactCalibration,
    curls: &FingerSpec,
    spread: &FingerSpec,
    selector: &HandContact,
    clearance: f64,
    out: &mut Vec3,
) -> bool {
    let geometry = &calibration.geometry;
    if geometry.hand_present != Some(true)
        || !geometry.metric_scale.is_finite()
        || geometry.metric_scale <= 0.0
    {
        return false;
    }
    let surface = match selector {
        HandContact::Palm { surface, .. } | HandContact::Finger { surface, .. } => {
            surface.unwrap_or(ContactSurface::Center)
        }
    };
    if surface != ContactSurface::Center && (!clearance.is_finite() || clearance < 0.0) {
        return false;
    }
    let mut contact_point = Vec3::default();
    let mut contact_normal = Vec3::default();
    match *selector {
        HandContact::Palm { region, .. } => {
            match (region, &calibration.palm_center) {
                (PalmRegion::Heel, _) => {
                    contact_point.set(0.0, 0.0, 0.0);
                }
                (PalmRegion::Center, Some(center)) => {
                    contact_point.copy(center);
                }
                (PalmRegion::Center, None) => return false,
            }
            if surface != ContactSurface::Center {
                let Some(palm_normal) = &calibration.palm_normal else {
                    return false;
                };
                contact_normal.copy(palm_normal);
            }
        }
        HandContact::Finger {
            finger,
            segment,
            fraction,
            ..
        } => {
            if !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
                return false;
            }
            let Some(segment) = calibration
                .segments
                .iter()
                .find(|entry| entry.finger == finger && entry.segment == segment)
            else {
                return false;
            };
            let mut contact_start = Mat4::default();
            let mut contact_end = Mat4::default();
            evaluate_finger_path(
                geometry,
                &geometry.points[segment.start],
                curls,
                spread,
                &mut contact_start,
            );
            evaluate_finger_path(
                geometry,
                &geometry.points[segment.end],
                curls,
                spread,
                &mut contact_end,
            );
            contact_point.set_from_matrix_position(&contact_start);
            let mut contact_end_point = Vec3::default();
            contact_end_point.set_from_matrix_position(&contact_end);
            contact_point
                .lerp(&contact_end_point, fraction)
                .multiply_scalar(geometry.metric_scale);
            if surface != ContactSurface::Center {
                let Some(normal) = &segment.normal else {
                    return false;
                };
                let mut contact_linear = Mat3::default();
                contact_linear.set_from_matrix4(&contact_start);
                let determinant = contact_linear.determinant();
                if !determinant.is_finite() || determinant == 0.0 {
                    return false;
                }
                contact_normal
                    .copy(normal)
                    .apply_matrix3(contact_linear.invert().transpose());
                if !finite_vector(&contact_normal) || contact_normal.length_sq() == 0.0 {
                    return false;
                }
                contact_normal.normalize();
            }
        }
    }
    if surface != ContactSurface::Center {
        contact_point.add_scaled_vector(
            &contact_normal,
            if surface == ContactSurface::Pad {
                clearance
            } else {
                -clearance
            },
        );
    }
    if !finite_vector(&contact_point) {
        return false;
    }
    out.copy(&contact_point);
    true
}

#[cfg(test)]
mod tests;
