use super::*;
use crate::math::Mat4;
use crate::rig::testkit::{Driven, avatar, bone, euler, with_helper_above};

fn v(x: f64, y: f64, z: f64) -> Option<Vec3> {
    Some(Vec3::new(x, y, z))
}

/// `interposeBone`: a carrier at `fraction` of `slot`'s offset, turned by `rotation`, which
/// `slot` is attached to with its world pose kept.
fn interpose(
    g: &Graph,
    p: &Profile,
    slot: BoneSlot,
    rotation: [f64; 3],
    fraction: f64,
) -> (Graph, Profile) {
    let child = bone(p, slot);
    let mut at = g.local_position(child);
    at.multiply_scalar(fraction);
    let turn = euler(rotation[0], rotation[1], rotation[2]);
    let one = Vec3::new(1.0, 1.0, 1.0);
    let mut carrier = Mat4::default();
    carrier.compose(&at, &turn, &one);
    carrier.invert();
    let mut local = Mat4::default();
    local.compose(
        &g.local_position(child),
        &g.local_quaternion(child),
        &g.local_scale(child),
    );
    let mut attached = Mat4::default();
    attached.multiply_matrices(&carrier, &local);
    let (mut position, mut quaternion, mut scale) =
        (Vec3::default(), Quat::default(), Vec3::default());
    attached.decompose(&mut position, &mut quaternion, &mut scale);
    let (mut g, p, helper) = with_helper_above(g, p, child, &at, &turn, &one);
    let moved = helper + 1;
    g.set_local_position(moved, &position);
    g.set_local_quaternion(moved, &quaternion);
    g.set_local_scale(moved, &scale);
    g.update_matrix_world(0, true);
    (g, p)
}

fn world_direction_of(h: &mut Driven, slot: BoneSlot) -> Vec3 {
    let b = bone(&h.profile, slot);
    h.graph.update_matrix_world(0, true);
    let mut d = h.profile.rest_dir[slot as usize].unwrap();
    d.apply_quaternion(&h.graph.world_quaternion(b)).normalize();
    d
}

// --- tests/rig/arm-legacy-chain.test.ts ----------------------------------------------------

const DIRS: [Option<Vec3>; 4] = [
    Some(Vec3::new(0.97, 0.18, 0.12)),
    Some(Vec3::new(0.62, -0.58, 0.53)),
    Some(Vec3::new(0.08, -0.12, 0.99)),
    Some(Vec3::new(0.2, 0.05, 0.98)),
];

#[test]
fn aims_every_link_through_a_carrier_bone_interposed_in_the_chain() {
    let (g, p) = avatar();
    let (g, p) = interpose(&g, &p, BoneSlot::LowerArmR, [0.31, -0.42, 0.57], 0.5);
    let (g, p) = interpose(&g, &p, BoneSlot::HandR, [-0.27, 0.36, 0.19], 0.4);
    let lower = bone(&p, BoneSlot::LowerArmR);
    let hand = bone(&p, BoneSlot::HandR);
    assert_ne!(g.parent_of(lower), p.bone(BoneSlot::UpperArmR));
    assert_ne!(g.parent_of(hand), Some(lower));
    let mut h = Driven::of(g, p);
    h.limits = false;

    h.aim_arm_legacy(Side::R, &DIRS, 0.0, None, 1.0);

    for (slot, want) in [
        (BoneSlot::UpperArmR, DIRS[1]),
        (BoneSlot::LowerArmR, DIRS[2]),
        (BoneSlot::HandR, DIRS[3]),
    ] {
        let mut target = want.unwrap();
        target.normalize();
        assert!(
            world_direction_of(&mut h, slot).angle_to(&target) < 1e-6,
            "{slot:?}"
        );
    }
}

#[test]
fn holds_a_carrier_above_an_unaimed_upper_arm() {
    // With no upper-arm direction the upper arm rests under its real parent, so the links
    // below are aimed from where it actually is.
    let (g, p) = avatar();
    let (g, p) = interpose(&g, &p, BoneSlot::UpperArmR, [0.31, -0.42, 0.57], 0.5);
    let upper = bone(&p, BoneSlot::UpperArmR);
    assert_ne!(g.parent_of(upper), p.bone(BoneSlot::ShoulderR));
    let mut h = Driven::of(g, p);
    h.limits = false;
    let mut dirs = DIRS;
    dirs[ArmSlot::UpperArm as usize] = None;

    h.aim_arm_legacy(Side::R, &dirs, 0.0, None, 1.0);

    for (slot, want) in [(BoneSlot::LowerArmR, DIRS[2]), (BoneSlot::HandR, DIRS[3])] {
        let mut target = want.unwrap();
        target.normalize();
        assert!(
            world_direction_of(&mut h, slot).angle_to(&target) < 1e-6,
            "{slot:?}"
        );
    }
}

/// The direct-chain pose legacy aiming produces; carrier handling must not perturb it.
const DIRECT_CHAIN: [[f64; 4]; 4] = [
    [
        0.0,
        -0.06073764267905947,
        0.09110646401858921,
        0.9939871985975576,
    ],
    [
        0.8750971991677953,
        -0.42201809309429394,
        0.20025045706242162,
        0.12651235337320635,
    ],
    [
        -0.3686596031308643,
        0.3859315640306271,
        0.17182780287242339,
        0.8280230256848553,
    ],
    [
        -0.2741408299207991,
        0.09769154370491118,
        -0.03585446588758928,
        0.9560426899123289,
    ],
];

#[test]
fn poses_a_direct_chain_exactly_as_before() {
    let mut h = Driven::new();
    h.limits = false;
    h.aim_arm_legacy(Side::R, &DIRS, 0.3, v(0.1, -0.9, 0.4).as_ref(), 0.8);
    let posed = [
        ArmSlot::Shoulder,
        ArmSlot::UpperArm,
        ArmSlot::LowerArm,
        ArmSlot::Hand,
    ]
    .map(|slot| {
        let q = h
            .graph
            .local_quaternion(bone(&h.profile, BoneSlot::arm(slot, Side::R)));
        [q.x, q.y, q.z, q.w]
    });
    assert_eq!(posed, DIRECT_CHAIN);
}

// --- tests/rig/arm-twists-lifecycle.test.ts, the chain's half ------------------------------

#[test]
fn stages_actual_legacy_roll_after_the_final_wrist() {
    for side in Side::BOTH {
        let mut h = Driven::new();
        h.limits = false;
        let sign = if side == Side::L { -1.0 } else { 1.0 };
        let dirs = [v(sign, 0.0, 0.0); 4];
        let upper = h.profile.arm_twists[side as usize].unwrap();
        let lower = h.profile.arm_twists[2 + side as usize].unwrap();
        let upper_rest = h.graph.local_quaternion(upper.helper);
        let lower_rest = h.graph.local_quaternion(lower.helper);
        let angle = 80.0 * (core::f64::consts::PI / 180.0);
        let axis = rest_dir(&h.profile, ArmSlot::LowerArm, side);
        let mut palm = h.hands.palm_local()[side as usize].expect("missing palm");
        palm.apply_axis_angle(&axis, angle);

        h.aim_arm_legacy(side, &dirs, 0.0, Some(&palm), 1.0);

        let expected = |share: f64, rest: &Quat| {
            let mut q = twist_about(&axis, angle * share);
            *q.multiply(rest)
        };
        let got = |b: u32| h.graph.local_quaternion(b);
        assert!(got(upper.helper).angle_to(&expected(0.3, &upper_rest)) < 1e-7);
        assert!(got(lower.helper).angle_to(&expected(0.2, &lower_rest)) < 1e-7);
        assert!(got(lower.primary).angle_to(&twist_about(&axis, angle * 0.6)) < 1e-7);
        h.twists.as_ref().unwrap().reset(&mut h.graph);
        assert_eq!(h.graph.local_quaternion(upper.helper), upper_rest);
        assert_eq!(h.graph.local_quaternion(lower.helper), lower_rest);
    }
}
