//! `rig/arm-configuration.ts`: how the roll that turns the palm to face somewhere is split up
//! the arm, and the anatomical configuration of an arm in both directions.
//!
//! Three joints turn a palm over, and only one of them is below the elbow.
//! Rotating the humerus about its own axis carries the whole limb round; the
//! radius crossing the ulna adds pronation; the wrist itself contributes nothing
//! at all — it has no axial degree of freedom, and what a rig puts on the hand
//! bone is pronation rendered in the wrong place, because the skeleton has no
//! twist bone to put it on.
//!
//! Spending them in that order matters, and getting it wrong is what this used to
//! do. Charging the whole roll to forearm and wrist gave a hand reaching for the
//! mouth 150 degrees of pronation against a limit of 80 — nearly twice the range
//! a forearm has, while the shoulder above it sat unrotated with its own range
//! untouched. Skin weighted across a joint twisted that far collapses to zero
//! volume, so it does not merely look wrong: the wrist disappears.
//!
//! The shoulder is asked first, then the forearm, and the wrist takes only the
//! share of the forearm's pronation that has to be rendered above the joint for
//! the twist to reach the hand.
//!
//! The TS keeps forward scratch on each result and inverse scratch per output object; both are
//! written before they are read in every call, so here they are locals of the call.

use crate::anatomy::arm_frame::{humeral_reference, lateral_reference};
use crate::anatomy::joints::{JointDof, JointTable};
use crate::anatomy::strain::{clamp_dof, elevation_ceiling};
use crate::math::f::{acos, atan2, cos, hypot, js_max, js_round, sin, sqrt};
use crate::math::{Quat, Vec3, clamp};
use crate::profile::Side;
use core::f64::consts::PI;

// PRONATION_SPLIT is a rendering choice, not an anatomical one: both parts are
// the same rotation, and the measurement reports their sum as pronation. A real
// forearm twists progressively along its length, so the lower bone taking the
// larger share is what looks right.
pub const PRONATION_SPLIT: f64 = 0.4; // of the total pronation, the share on the hand

/// A bone's rest axis and rotation as handed to [`capture_arm_calibration`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoneCalibrationInput {
    pub axis: Vec3,
    pub rest: Quat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UpperCalibrationInput {
    pub axis: Vec3,
    pub rest: Quat,
    pub front: Vec3,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandCalibrationInput {
    pub axis: Vec3,
    pub rest: Quat,
    pub palm: Vec3,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmCalibrationInput<'a> {
    pub upper: UpperCalibrationInput,
    pub lower: BoneCalibrationInput,
    pub hand: HandCalibrationInput,
    pub radial_sign: f64,
    pub joints: &'a JointTable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoneCalibration {
    pub axis: Vec3,
    pub rest: Quat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UpperCalibration {
    pub axis: Vec3,
    pub rest: Quat,
    pub front: Vec3,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandCalibration {
    pub axis: Vec3,
    pub rest: Quat,
    pub palm: Vec3,
}

/// Rest geometry and hard joint ranges captured independently of a live rig.
#[derive(Clone, Debug, PartialEq)]
pub struct ArmCalibration {
    pub upper: UpperCalibration,
    pub lower: BoneCalibration,
    pub hand: HandCalibration,
    pub radial_sign: f64,
    pub joints: JointTable,
}

/// Why [`capture_arm_calibration`] refused, one per message the TS throws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationRefusal {
    /// "arm calibration axis must be nonzero"
    ZeroAxis,
    /// "upper humeral front must not parallel its axis"
    FrontAlongAxis,
    /// "hand palm normal must not parallel its axis"
    PalmAlongAxis,
    /// "wrist hard ranges must stay inside a 90 degree combined bend"
    WristBeyondInverse,
}

/// Anatomical angles for one arm; angles remain scalar and unwrapped.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ArmConfiguration {
    pub shoulder_plane: f64,
    /// Fraction of the plane's own elevation ceiling; unbounded requests may exceed 1.
    pub shoulder_lift: f64,
    pub humeral_rotation: f64,
    pub elbow_flex: f64,
    /// Total pronation, split between forearm and hand rendering.
    pub forearm_roll: f64,
    pub wrist_flex: f64,
    pub wrist_dev: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ArmDirections {
    pub upper_arm: Vec3,
    pub lower_arm: Vec3,
    pub hand: Vec3,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmForwardContext {
    pub side: Side,
    pub shoulder: Vec3,
    pub upper_length: f64,
    pub lower_length: f64,
    pub up: Vec3,
    pub right: Vec3,
    pub forward: Vec3,
    /// World frame of the parent above the upper-arm bone.
    pub upper_parent_world: Quat,
}

#[derive(Clone, Copy, Debug, Default)]
struct ArmForwardScratch {
    lateral: Vec3,
    bend: Vec3,
    reference: Vec3,
    perp: Vec3,
    current_axis: Vec3,
    current_front: Vec3,
    current_palm: Vec3,
    neutral_palm: Vec3,
    radial: Vec3,
    wrist_swing: Vec3,
    cross: Vec3,
    upper_rest_world: Quat,
    lower_rest_world: Quat,
    lower_neutral_world: Quat,
    hand_rest_world: Quat,
    hand_neutral_world: Quat,
    swing: Quat,
    twist: Quat,
}

#[derive(Clone, Copy, Debug, Default)]
struct ArmInverseScratch {
    u: Vec3,
    l: Vec3,
    h: Vec3,
    lateral: Vec3,
    bend: Vec3,
    reference: Vec3,
    perp: Vec3,
    normal: Vec3,
    radial: Vec3,
    swing: Vec3,
    twist: Quat,
    neutral: ArmForwardResult,
    neutral_scratch: ArmForwardScratch,
}

/// Directions, positions and bone rotations for one forward-kinematic pose. The default is
/// `makeArmForwardResult`'s: zero vectors and identity rotations.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ArmForwardResult {
    pub u: Vec3,
    pub l: Vec3,
    pub h: Vec3,
    pub palm: Vec3,
    pub elbow: Vec3,
    pub wrist: Vec3,
    pub upper_world: Quat,
    pub lower_world: Quat,
    pub hand_world: Quat,
    pub upper_local: Quat,
    pub lower_local: Quat,
    pub hand_local: Quat,
}

// arm-configuration.ts validateWristInverseDomain
fn validate_wrist_inverse_domain(joints: &JointTable) -> Result<(), CalibrationRefusal> {
    let flexion = joints.wrist.flexion.max;
    let deviation = joints.wrist.deviation.max;
    let max_flexion = js_max(flexion[0].abs(), flexion[1].abs());
    let max_deviation = js_max(deviation[0].abs(), deviation[1].abs());

    // The exact wrist inverse loses its palm-normal projection at 90 degrees.
    // Reject a hard-range rectangle that could reach that singular pose.
    if hypot(&[max_flexion, max_deviation]) >= PI / 2.0 {
        return Err(CalibrationRefusal::WristBeyondInverse);
    }
    Ok(())
}

// arm-configuration.ts unitAxis
fn unit_axis(mut axis: Vec3) -> Result<Vec3, CalibrationRefusal> {
    if axis.length_sq() < 1e-12 {
        return Err(CalibrationRefusal::ZeroAxis);
    }
    Ok(*axis.normalize())
}

// arm-configuration.ts captureArmCalibration
//
// Copy all avatar-owned rest data so later bone edits cannot change this calibration.
pub fn capture_arm_calibration(
    input: &ArmCalibrationInput,
) -> Result<ArmCalibration, CalibrationRefusal> {
    let upper_axis = unit_axis(input.upper.axis)?;
    let mut upper_front = input.upper.front;
    upper_front.add_scaled_vector(&upper_axis, -input.upper.front.dot(&upper_axis));
    if upper_front.length_sq() < 1e-12 {
        return Err(CalibrationRefusal::FrontAlongAxis);
    }
    upper_front.normalize();

    let lower_axis = unit_axis(input.lower.axis)?;
    let hand_axis = unit_axis(input.hand.axis)?;
    let mut hand_palm = input.hand.palm;
    hand_palm.add_scaled_vector(&hand_axis, -input.hand.palm.dot(&hand_axis));
    if hand_palm.length_sq() < 1e-12 {
        return Err(CalibrationRefusal::PalmAlongAxis);
    }
    hand_palm.normalize();
    let joints = input.joints.clone();
    validate_wrist_inverse_domain(&joints)?;

    let normalized = |q: &Quat| {
        let mut q = *q;
        q.normalize();
        q
    };
    Ok(ArmCalibration {
        upper: UpperCalibration {
            axis: upper_axis,
            front: upper_front,
            rest: normalized(&input.upper.rest),
        },
        lower: BoneCalibration {
            axis: lower_axis,
            rest: normalized(&input.lower.rest),
        },
        hand: HandCalibration {
            axis: hand_axis,
            palm: hand_palm,
            rest: normalized(&input.hand.rest),
        },
        radial_sign: if input.radial_sign < 0.0 { -1.0 } else { 1.0 },
        joints,
    })
}

// arm-configuration.ts aimWorld
//
// Build a calibrated local/world quaternion for a bone whose child axis is aimed.
fn aim_world(
    rest_world: &Quat,
    local_axis: &Vec3,
    target: &Vec3,
    current_axis: &mut Vec3,
    swing: &mut Quat,
    out: &mut Quat,
) {
    current_axis
        .copy(local_axis)
        .apply_quaternion(rest_world)
        .normalize();
    swing.set_from_unit_vectors(current_axis, target);
    out.copy(swing).multiply(rest_world);
}

// arm-configuration.ts aimUpper
//
// Match a calibrated local direction and front to the chosen humeral frame.
fn aim_upper(
    calibration: &ArmCalibration,
    context: &ArmForwardContext,
    u: &Vec3,
    bend: &Vec3,
    out: &mut Quat,
    scratch: &mut ArmForwardScratch,
) {
    scratch
        .upper_rest_world
        .copy(&context.upper_parent_world)
        .multiply(&calibration.upper.rest);
    aim_world(
        &scratch.upper_rest_world,
        &calibration.upper.axis,
        u,
        &mut scratch.current_axis,
        &mut scratch.swing,
        out,
    );
    scratch
        .current_front
        .copy(&calibration.upper.front)
        .apply_quaternion(out);
    let along = -scratch.current_front.dot(u);
    scratch
        .current_front
        .add_scaled_vector(u, along)
        .normalize();
    let angle = atan2(
        scratch
            .cross
            .cross_vectors(&scratch.current_front, bend)
            .dot(u),
        scratch.current_front.dot(bend),
    );
    scratch.twist.set_from_axis_angle(u, angle);
    out.premultiply(&scratch.twist);
}

// arm-configuration.ts neutralHandFrame
//
// Shared zero-roll hand frame for forward poses and their direction inverse.
fn neutral_hand_frame(
    calibration: &ArmCalibration,
    context: &ArmForwardContext,
    u: &Vec3,
    l: &Vec3,
    bend: &Vec3,
    out: &mut ArmForwardResult,
    s: &mut ArmForwardScratch,
) {
    aim_upper(calibration, context, u, bend, &mut out.upper_world, s);
    s.lower_rest_world
        .copy(&out.upper_world)
        .multiply(&calibration.lower.rest);
    aim_world(
        &s.lower_rest_world,
        &calibration.lower.axis,
        l,
        &mut s.current_axis,
        &mut s.swing,
        &mut s.lower_neutral_world,
    );
    s.hand_rest_world
        .copy(&s.lower_neutral_world)
        .multiply(&calibration.hand.rest);
    aim_world(
        &s.hand_rest_world,
        &calibration.hand.axis,
        l,
        &mut s.current_axis,
        &mut s.swing,
        &mut s.hand_neutral_world,
    );
    s.neutral_palm
        .copy(&calibration.hand.palm)
        .apply_quaternion(&s.hand_neutral_world);
    let along = -s.neutral_palm.dot(l);
    s.neutral_palm.add_scaled_vector(l, along).normalize();
}

// arm-configuration.ts aimHand
//
// Aim the hand to an axis and palm normal with a world-space roll about its axis.
fn aim_hand(
    calibration: &ArmCalibration,
    parent_world: &Quat,
    target_axis: &Vec3,
    target_palm: &Vec3,
    out: &mut Quat,
    scratch: &mut ArmForwardScratch,
) {
    scratch
        .hand_rest_world
        .copy(parent_world)
        .multiply(&calibration.hand.rest);
    aim_world(
        &scratch.hand_rest_world,
        &calibration.hand.axis,
        target_axis,
        &mut scratch.current_axis,
        &mut scratch.swing,
        out,
    );

    scratch
        .current_palm
        .copy(&calibration.hand.palm)
        .apply_quaternion(out);
    let along = -scratch.current_palm.dot(target_axis);
    scratch
        .current_palm
        .add_scaled_vector(target_axis, along)
        .normalize();
    scratch
        .neutral_palm
        .copy(target_palm)
        .add_scaled_vector(target_axis, -target_palm.dot(target_axis))
        .normalize();
    let angle = atan2(
        scratch
            .cross
            .cross_vectors(&scratch.current_palm, &scratch.neutral_palm)
            .dot(target_axis),
        scratch.current_palm.dot(&scratch.neutral_palm),
    );
    scratch.twist.set_from_axis_angle(target_axis, angle);
    out.premultiply(&scratch.twist);
}

// arm-configuration.ts boundArmConfiguration
//
// Explicitly bound a requested configuration to the captured hard joint ranges.
pub fn bound_arm_configuration<'o>(
    configuration: &ArmConfiguration,
    calibration: &ArmCalibration,
    out: &'o mut ArmConfiguration,
) -> &'o mut ArmConfiguration {
    let joints = &calibration.joints;
    out.shoulder_plane = configuration.shoulder_plane;
    out.shoulder_lift = clamp(configuration.shoulder_lift, 0.0, 1.0);
    out.humeral_rotation = clamp_dof(configuration.humeral_rotation, &joints.shoulder.rotation);
    out.elbow_flex = clamp_dof(configuration.elbow_flex, &joints.elbow.flexion);
    out.forearm_roll = clamp_dof(configuration.forearm_roll, &joints.elbow.rotation);
    out.wrist_flex = clamp_dof(configuration.wrist_flex, &joints.wrist.flexion);
    out.wrist_dev = clamp_dof(configuration.wrist_dev, &joints.wrist.deviation);
    out
}

// arm-configuration.ts forwardArm
//
// Pure forward kinematics for one anatomically configured arm.
pub fn forward_arm<'o>(
    configuration: &ArmConfiguration,
    calibration: &ArmCalibration,
    context: &ArmForwardContext,
    out: &'o mut ArmForwardResult,
) -> &'o mut ArmForwardResult {
    let mut s = ArmForwardScratch::default();
    let plane = configuration.shoulder_plane;
    let theta = configuration.shoulder_lift
        * elevation_ceiling(plane, &calibration.joints.shoulder.elevation).max;
    s.lateral.copy(&context.right);
    if context.side == Side::L {
        s.lateral.negate();
    }
    out.u
        .copy(&context.up)
        .multiply_scalar(-cos(theta))
        .add_scaled_vector(&s.lateral, sin(theta) * cos(plane))
        .add_scaled_vector(&context.forward, sin(theta) * sin(plane))
        .normalize();

    let humeral_rotation = configuration.humeral_rotation;
    let flex = configuration.elbow_flex;
    humeral_reference(&out.u, &context.up, &context.forward, &mut s.reference);
    lateral_reference(
        &out.u,
        &s.reference,
        &context.up,
        &context.forward,
        &s.lateral,
        &mut s.perp,
    );
    s.bend
        .copy(&s.reference)
        .multiply_scalar(cos(humeral_rotation))
        .add_scaled_vector(&s.perp, sin(humeral_rotation))
        .normalize();
    let u = out.u;
    out.l
        .copy(&u)
        .multiply_scalar(cos(flex))
        .add_scaled_vector(&s.bend, sin(flex))
        .normalize();

    let (l, bend) = (out.l, s.bend);
    neutral_hand_frame(calibration, context, &u, &l, &bend, out, &mut s);
    out.upper_local
        .copy(&context.upper_parent_world)
        .invert()
        .multiply(&out.upper_world);

    let forearm_roll = configuration.forearm_roll;
    let wrist_flex = configuration.wrist_flex;
    let wrist_dev = configuration.wrist_dev;
    s.twist.set_from_axis_angle(&out.l, forearm_roll);
    out.palm
        .copy(&s.neutral_palm)
        .apply_quaternion(&s.twist)
        .normalize();
    let wrist_angle = hypot(&[wrist_flex, wrist_dev]);
    if wrist_angle < 1e-12 {
        out.h.copy(&l);
    } else {
        s.radial
            .cross_vectors(&out.palm, &out.l)
            .multiply_scalar(calibration.radial_sign)
            .normalize();
        s.wrist_swing
            .copy(&out.palm)
            .multiply_scalar(wrist_flex / wrist_angle)
            .add_scaled_vector(&s.radial, wrist_dev / wrist_angle);
        out.h
            .copy(&l)
            .multiply_scalar(cos(wrist_angle))
            .add_scaled_vector(&s.wrist_swing, sin(wrist_angle))
            .normalize();
        out.palm
            .multiply_scalar(cos(wrist_angle))
            .add_scaled_vector(&l, (-sin(wrist_angle) * wrist_flex) / wrist_angle)
            .normalize();
    }

    let carry = forearm_roll * (1.0 - PRONATION_SPLIT);
    out.lower_local
        .copy(&out.upper_world)
        .invert()
        .multiply(&s.lower_neutral_world);
    s.twist.set_from_axis_angle(&calibration.lower.axis, carry);
    out.lower_local.multiply(&s.twist);
    let (upper_world, lower_local) = (out.upper_world, out.lower_local);
    out.lower_world.copy(&upper_world).multiply(&lower_local);

    let (lower_world, h, palm) = (out.lower_world, out.h, out.palm);
    aim_hand(
        calibration,
        &lower_world,
        &h,
        &palm,
        &mut out.hand_world,
        &mut s,
    );
    out.hand_local
        .copy(&lower_world)
        .invert()
        .multiply(&out.hand_world);

    out.elbow
        .copy(&context.shoulder)
        .add_scaled_vector(&u, context.upper_length);
    let elbow = out.elbow;
    out.wrist
        .copy(&elbow)
        .add_scaled_vector(&l, context.lower_length);
    out
}

// arm-configuration.ts finiteVector
fn finite_vector(value: &Vec3) -> bool {
    value.x.is_finite() && value.y.is_finite() && value.z.is_finite()
}

// arm-configuration.ts unitVector
fn unit_vector(value: &Vec3) -> bool {
    finite_vector(value) && (value.length_sq() - 1.0).abs() < 1e-4
}

// arm-configuration.ts unitQuaternion
fn unit_quaternion(value: &Quat) -> bool {
    value.x.is_finite()
        && value.y.is_finite()
        && value.z.is_finite()
        && value.w.is_finite()
        // `lengthSq`, which sums the same products in the same order as `dot`.
        && (value.dot(value) - 1.0).abs() < 1e-4
}

// arm-configuration.ts finiteRange
fn finite_range(value: &[f64; 2]) -> bool {
    value[0].is_finite() && value[1].is_finite() && value[0] <= value[1]
}

// arm-configuration.ts validContextFrame
fn valid_context_frame(context: &ArmForwardContext) -> bool {
    if !(unit_vector(&context.up)
        && unit_vector(&context.right)
        && unit_vector(&context.forward)
        && unit_quaternion(&context.upper_parent_world)
        && finite_vector(&context.shoulder)
        && context.upper_length.is_finite()
        && context.lower_length.is_finite())
        || context.upper_length <= 0.0
        || context.lower_length <= 0.0
    {
        return false;
    }
    context.up.dot(&context.right).abs() < 1e-4
        && context.up.dot(&context.forward).abs() < 1e-4
        && context.right.dot(&context.forward).abs() < 1e-4
}

// arm-configuration.ts validCalibrationFrame
fn valid_calibration_frame(calibration: &ArmCalibration) -> bool {
    if !(unit_vector(&calibration.upper.axis)
        && unit_vector(&calibration.upper.front)
        && unit_quaternion(&calibration.upper.rest)
        && unit_vector(&calibration.lower.axis)
        && unit_quaternion(&calibration.lower.rest)
        && unit_vector(&calibration.hand.axis)
        && unit_vector(&calibration.hand.palm)
        && unit_quaternion(&calibration.hand.rest))
        || calibration.upper.axis.dot(&calibration.upper.front).abs() >= 1e-4
        || calibration.hand.axis.dot(&calibration.hand.palm).abs() >= 1e-4
        || (calibration.radial_sign != -1.0 && calibration.radial_sign != 1.0)
    {
        return false;
    }
    let joints = &calibration.joints;
    let dofs: [&JointDof; 5] = [
        &joints.shoulder.rotation,
        &joints.elbow.flexion,
        &joints.elbow.rotation,
        &joints.wrist.flexion,
        &joints.wrist.deviation,
    ];
    if joints.shoulder.elevation.len() < 2 || !dofs.iter().all(|d| finite_range(&d.max)) {
        return false;
    }
    let rows = &joints.shoulder.elevation;
    for (index, row) in rows.iter().enumerate() {
        if !row.iter().all(|v| v.is_finite()) {
            return false;
        }
        if index > 0 && row[0] <= rows[index - 1][0] {
            return false;
        }
    }
    let wrist_flexion = joints.wrist.flexion.max;
    let wrist_deviation = joints.wrist.deviation.max;
    let max_flexion = js_max(wrist_flexion[0].abs(), wrist_flexion[1].abs());
    let max_deviation = js_max(wrist_deviation[0].abs(), wrist_deviation[1].abs());
    hypot(&[max_flexion, max_deviation]) < PI / 2.0
}

// arm-configuration.ts unwrapNear
fn unwrap_near(angle: f64, reference: f64) -> f64 {
    reference + atan2(sin(angle - reference), cos(angle - reference))
}

// arm-configuration.ts nearestSupportedRoll
fn nearest_supported_roll(angle: f64, previous: Option<f64>, bounds: &[f64; 2]) -> f64 {
    let turn = PI * 2.0;
    let first = ((bounds[0] - angle) / turn).ceil();
    let last = ((bounds[1] - angle) / turn).floor();
    if first > last {
        return angle;
    }
    let target = previous.filter(|p| p.is_finite()).unwrap_or(0.0);
    let nearest = js_round((target - angle) / turn);
    angle + clamp(nearest, first, last) * turn
}

// arm-configuration.ts configurationOfDirections
//
// Invert measured world directions into an unbounded anatomical request.
// A true result means the geometry could be inverted, not that it is feasible.
pub fn configuration_of_directions(
    directions: &ArmDirections,
    palm: Option<&Vec3>,
    calibration: &ArmCalibration,
    context: &ArmForwardContext,
    previous: Option<&ArmConfiguration>,
    out: &mut ArmConfiguration,
) -> bool {
    if !(finite_vector(&directions.upper_arm)
        && finite_vector(&directions.lower_arm)
        && finite_vector(&directions.hand))
        || directions.upper_arm.length_sq() < 1e-12
        || directions.lower_arm.length_sq() < 1e-12
        || directions.hand.length_sq() < 1e-12
        || palm.is_some_and(|palm| !finite_vector(palm))
        || !valid_calibration_frame(calibration)
        || !valid_context_frame(context)
    {
        return false;
    }

    let mut s = ArmInverseScratch::default();
    s.u.copy(&directions.upper_arm).normalize();
    s.l.copy(&directions.lower_arm).normalize();
    s.h.copy(&directions.hand).normalize();
    let previous_plane = previous
        .map(|p| p.shoulder_plane)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let previous_rotation = previous
        .map(|p| p.humeral_rotation)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let previous_roll = previous.map(|p| p.forearm_roll).filter(|v| v.is_finite());

    s.lateral.copy(&context.right);
    if context.side == Side::L {
        s.lateral.negate();
    }
    let theta = acos(clamp(-s.u.dot(&context.up), -1.0, 1.0));
    s.swing
        .copy(&s.u)
        .add_scaled_vector(&context.up, -s.u.dot(&context.up));
    let plane = if s.swing.length_sq() < 1e-10 {
        previous_plane
    } else {
        unwrap_near(
            atan2(s.swing.dot(&context.forward), s.swing.dot(&s.lateral)),
            previous_plane,
        )
    };
    let ceiling = elevation_ceiling(plane, &calibration.joints.shoulder.elevation).max;
    if !ceiling.is_finite() || ceiling <= 0.0 {
        return false;
    }

    let elbow_cos = clamp(s.u.dot(&s.l), -1.0, 1.0);
    let elbow_flex = acos(elbow_cos);
    let bend_length_sq = s
        .bend
        .copy(&s.l)
        .add_scaled_vector(&s.u, -elbow_cos)
        .length_sq();
    humeral_reference(&s.u, &context.up, &context.forward, &mut s.reference);
    lateral_reference(
        &s.u,
        &s.reference,
        &context.up,
        &context.forward,
        &s.lateral,
        &mut s.perp,
    );
    if s.reference.length_sq() < 1e-10 || s.perp.length_sq() < 1e-10 {
        return false;
    }
    let humeral_rotation = if bend_length_sq < 1e-10 {
        previous_rotation
    } else {
        atan2(
            s.bend.dot(&s.perp) / sqrt(bend_length_sq),
            s.bend.dot(&s.reference) / sqrt(bend_length_sq),
        )
    };
    s.bend
        .copy(&s.reference)
        .multiply_scalar(cos(humeral_rotation))
        .add_scaled_vector(&s.perp, sin(humeral_rotation))
        .normalize();

    neutral_hand_frame(
        calibration,
        context,
        &s.u,
        &s.l,
        &s.bend,
        &mut s.neutral,
        &mut s.neutral_scratch,
    );
    let neutral_palm = s.neutral_scratch.neutral_palm;
    if neutral_palm.length_sq() < 1e-10 || !finite_vector(&neutral_palm) {
        return false;
    }
    let wrist_cos = clamp(s.l.dot(&s.h), -1.0, 1.0);
    let wrist_angle = acos(wrist_cos);

    let mut forearm_roll = previous_roll.unwrap_or(0.0);
    if let Some(palm) = palm {
        s.normal.copy(palm).add_scaled_vector(&s.l, -palm.dot(&s.l));
        if s.normal.length_sq() < 1e-10 {
            return false;
        }
        s.normal.normalize();
        if wrist_cos < 0.0 {
            s.normal.negate();
        }
        let roll = atan2(
            s.swing.cross_vectors(&neutral_palm, &s.normal).dot(&s.l),
            neutral_palm.dot(&s.normal),
        );
        forearm_roll =
            nearest_supported_roll(roll, previous_roll, &calibration.joints.elbow.rotation.max);
    } else {
        s.twist.set_from_axis_angle(&s.l, forearm_roll);
        s.normal
            .copy(&neutral_palm)
            .apply_quaternion(&s.twist)
            .normalize();
    }

    s.swing.copy(&s.h).add_scaled_vector(&s.l, -wrist_cos);
    let mut wrist_flex = 0.0;
    let mut wrist_dev = 0.0;
    if wrist_angle > 1e-4 {
        if s.swing.length_sq() < 1e-10 {
            return false;
        }
        s.swing.normalize();
        s.radial
            .cross_vectors(&s.normal, &s.l)
            .multiply_scalar(calibration.radial_sign);
        if s.radial.length_sq() < 1e-10 {
            return false;
        }
        s.radial.normalize();
        wrist_flex = wrist_angle * s.swing.dot(&s.normal);
        wrist_dev = wrist_angle * s.swing.dot(&s.radial);
    }

    out.shoulder_plane = plane;
    out.shoulder_lift = theta / ceiling;
    out.humeral_rotation = humeral_rotation;
    out.elbow_flex = elbow_flex;
    out.forearm_roll = forearm_roll;
    out.wrist_flex = wrist_flex;
    out.wrist_dev = wrist_dev;
    true
}

#[cfg(test)]
mod tests;
