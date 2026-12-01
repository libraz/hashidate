//! The body context an arm feasibility sample replays: what it holds and how it is captured.

use crate::math::{Mat3, Quat, Vec3};
use crate::profile::{BoneSlot, Profile};
use crate::scene::graph::Graph;

/// The bones the body snapshot holds, in the TS `BODY_SNAPSHOT_SLOTS` order.
pub(super) const BODY_SNAPSHOT_SLOTS: [BoneSlot; 7] = [
    BoneSlot::Hips,
    BoneSlot::Spine,
    BoneSlot::Chest,
    BoneSlot::Neck,
    BoneSlot::Head,
    BoneSlot::ShoulderL,
    BoneSlot::ShoulderR,
];

/// The small body context reconstructed for each arm feasibility sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RigBodyPoseSnapshot {
    /// Per `BODY_SNAPSHOT_SLOTS`: present where that bone was resolved at construction.
    pub slots: [Option<Quat>; 7],
    pub hips_position: Vec3,
    /// Signed authored jump translation; the foot solver clamps its anchor lift.
    pub rise: f64,
    /// Radians about world up the skeleton is turned; the slots hold the pre-turn pelvis.
    pub turn: f64,
}

/// The pelvis around the last plant: what it was handed and what the plant left.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PlantRecord {
    pub(super) pre_plant_hips: Vec3,
    pub(super) post_plant_hips: Vec3,
    pub(super) pre_turn_hips_q: Quat,
    pub(super) post_turn_hips_q: Quat,
}

// rig.ts Rig.makeBodyPoseSnapshot
pub(super) fn make_body_pose_snapshot(p: &Profile) -> RigBodyPoseSnapshot {
    RigBodyPoseSnapshot {
        slots: BODY_SNAPSHOT_SLOTS.map(|slot| p.bone(slot).map(|_| Quat::default())),
        ..RigBodyPoseSnapshot::default()
    }
}

// rig.ts Rig.transportUp
//
// World-up metres expressed in the actual hips parent's local frame.
pub(super) fn transport_up(p: &Profile, graph: &mut Graph) -> Vec3 {
    let mut up = Vec3::new(0.0, 1.0, 0.0);
    if let Some(parent) = p
        .bone(BoneSlot::Hips)
        .and_then(|h| graph.three_parent_of(h))
    {
        graph.update_parent_world(parent);
        let mut inverse = Mat3::default();
        inverse
            .set_from_matrix4(&graph.current_parent_world(parent))
            .invert();
        up.apply_matrix3(&inverse);
    }
    up
}

// rig.ts Rig.captureBodyPose
pub(super) fn capture_body_pose(
    p: &Profile,
    graph: &mut Graph,
    plant: &PlantRecord,
    out: &mut RigBodyPoseSnapshot,
    rise: f64,
    turn: f64,
) {
    for (k, &slot) in BODY_SNAPSHOT_SLOTS.iter().enumerate() {
        if let (Some(bone), Some(target)) = (p.bone(slot), out.slots[k].as_mut()) {
            *target = graph.local_quaternion(bone);
        }
    }
    out.rise = rise;
    out.turn = turn;
    if let Some(hips) = p.bone(BoneSlot::Hips) {
        // Same for the yaw: the snapshot keeps the pelvis as posed, so replaying
        // the turn does not turn an already-turned pelvis again.
        if out.slots[0].is_some() && graph.local_quaternion(hips).equals(&plant.post_turn_hips_q) {
            out.slots[0] = Some(plant.pre_turn_hips_q);
        }
        // Contact may have corrected the pelvis. Preserve its authored input so
        // retries do not feed a previous leg correction back into the next one.
        let position = graph.local_position(hips);
        out.hips_position = if position.equals(&plant.post_plant_hips) {
            plant.pre_plant_hips
        } else {
            position
        };
        let up = transport_up(p, graph);
        out.hips_position.add_scaled_vector(&up, -out.rise);
    }
}
