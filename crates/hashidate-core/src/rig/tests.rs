use super::*;

use crate::anatomy::joints::JointTable;
use crate::rig::arm_configuration::CalibrationRefusal;
use crate::rig::hands::EMPTY_SPEC;
use crate::rig::testkit::{avatar, bone, centimetre, close};
use crate::scene::graph::{Parent, RECORD, flag};

const LEGS: [BoneSlot; 8] = [
    BoneSlot::UpperLegL,
    BoneSlot::LowerLegL,
    BoneSlot::FootL,
    BoneSlot::ToeL,
    BoneSlot::UpperLegR,
    BoneSlot::LowerLegR,
    BoneSlot::FootR,
    BoneSlot::ToeR,
];
const ARM: [ArmSlot; 4] = [
    ArmSlot::Shoulder,
    ArmSlot::UpperArm,
    ArmSlot::LowerArm,
    ArmSlot::Hand,
];
/// The links an outside edit leaves fixed, as `tests/rig/arm-static.test.ts` gives them.
const ARM_EDIT: [[f64; 3]; 4] = [
    [0.34, -0.83, 0.44],
    [0.38, -0.79, 0.48],
    [0.08, -0.36, 0.93],
    [0.1, -0.2, 0.97],
];
/// `BASE_POSE`, `BASE_PALM` and `BASE_FINGERS` of `motion/gestures/base.ts`.
const BASE_POSE: [[f64; 3]; 4] = [
    [0.95, -0.26, 0.06],
    [0.3, -0.94, 0.14],
    [0.17, -0.95, 0.26],
    [0.13, -0.96, 0.24],
];
const BASE_PALM: [f64; 3] = [-0.88, 0.06, -0.47];
const BASE_FINGERS: [f64; 5] = [0.22, 0.28, 0.34, 0.4, 0.46];

fn v(a: [f64; 3]) -> Vec3 {
    Vec3::new(a[0], a[1], a[2])
}

fn dirs(upper: [f64; 3]) -> [Option<Vec3>; 4] {
    [
        Some(v(ARM_EDIT[0])),
        Some(v(upper)),
        Some(v(ARM_EDIT[2])),
        Some(v(ARM_EDIT[3])),
    ]
}

fn build(edit: impl FnOnce(&mut Graph, &mut Profile)) -> (Graph, Rig) {
    let (mut g, mut p) = avatar();
    edit(&mut g, &mut p);
    let rig = Rig::new(p, &mut g);
    (g, rig)
}

fn plain() -> (Graph, Rig) {
    build(|_, _| {})
}

/// `buildRig({ legs: false })`: the profile names no leg.
fn no_legs(_: &mut Graph, p: &mut Profile) {
    for slot in LEGS {
        p.bones[slot as usize] = NO_NODE;
    }
}

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

/// Every node's raw state, skinned bind matrices included: a world getter would refresh a
/// stale matrix away.
fn matrices(g: &Graph) -> Vec<u64> {
    let mut out = Vec::new();
    for values in [
        &g.position,
        &g.quaternion,
        &g.scale,
        &g.matrix,
        &g.matrix_world,
        &g.bind_matrix,
        &g.bind_matrix_inverse,
    ] {
        out.extend(bits(values));
    }
    out
}

fn arm_quaternions(g: &Graph, p: &Profile) -> Vec<u64> {
    let mut out = Vec::new();
    for side in Side::BOTH {
        for slot in ARM {
            if let Some(b) = p.bone(BoneSlot::arm(slot, side)) {
                let q = g.local_quaternion(b);
                out.extend(bits(&[q.x, q.y, q.z, q.w]));
            }
        }
    }
    out
}

fn finger_quaternions(g: &Graph, p: &Profile) -> Vec<u64> {
    let mut out = Vec::new();
    for chain in &p.finger_bones {
        for &b in chain {
            let q = g.local_quaternion(b);
            out.extend(bits(&[q.x, q.y, q.z, q.w]));
        }
    }
    out
}

fn accepted_q(rig: &Rig, side: Side) -> [f64; 7] {
    rig.arm_driver(side).expect("a constrained arm").accepted_q
}

fn snapshot(rig: &Rig, side: Side) -> Option<ArmDriverAcceptedSnapshot> {
    rig.arm_driver(side).map(|d| {
        let mut s = ArmDriverAcceptedSnapshot::default();
        d.capture_accepted_state(&mut s);
        s
    })
}

/// Accepted driver states, sensed hands and accepted controls of both sides.
#[allow(clippy::type_complexity)]
fn histories(
    rig: &Rig,
) -> [(
    Option<ArmDriverAcceptedSnapshot>,
    Option<HandSensePose>,
    AcceptedArmState,
); 2] {
    Side::BOTH.map(|side| {
        (
            snapshot(rig, side),
            rig.last_accepted_hand_pose(side).copied(),
            *rig.accepted_arm_state(side),
        )
    })
}

/// The largest component difference of two rotations, either sign: `angleTo` floors at
/// several e-8 near identical rotations.
fn quaternion_delta(a: &Quat, b: &Quat) -> f64 {
    let sign = if a.dot(b) < 0.0 { -1.0 } else { 1.0 };
    [
        (a.x - sign * b.x).abs(),
        (a.y - sign * b.y).abs(),
        (a.z - sign * b.z).abs(),
        (a.w - sign * b.w).abs(),
    ]
    .into_iter()
    .fold(0.0, js_max)
}

/// The bones of one arm against the driver's accepted forward result.
fn arm_matches_accepted(rig: &Rig, g: &mut Graph, side: Side) -> f64 {
    let d = rig.arm_driver(side).expect("a constrained arm");
    let f = d.accepted_forward;
    let mut worst: f64 = 0.0;
    for (slot, q) in [
        (ArmSlot::UpperArm, f.upper_world),
        (ArmSlot::LowerArm, f.lower_world),
        (ArmSlot::Hand, f.hand_world),
    ] {
        let b = bone(&rig.p, BoneSlot::arm(slot, side));
        g.update_world_matrix(b, true, false, false);
        worst = js_max(worst, quaternion_delta(&g.world_quaternion(b), &q));
    }
    worst
}

/// A character-space direction in the body frame, as Body hands the rig its standing pose.
fn character(rig: &Rig, side: Side, d: [f64; 3]) -> Vec3 {
    let mut d = v(d);
    d.normalize();
    let sign = if side == Side::R { 1.0 } else { -1.0 };
    let mut w = *rig.anat.right();
    w.multiply_scalar(d.x * sign)
        .add_scaled_vector(rig.anat.up(), d.y)
        .add_scaled_vector(rig.anat.fwd(), d.z)
        .normalize();
    w
}

/// Body's standing pose, built from the gesture table's base pose in the current body frame.
fn standing(rig: &mut Rig, g: &mut Graph) -> [StandingArmPose; 2] {
    assert!(rig.anat.update(g));
    Side::BOTH.map(|side| {
        let link = |k: usize| {
            let rest = (k > 0).then(|| rig.p.arm_rest[k]).flatten();
            character(rig, side, rest.map_or(BASE_POSE[k], |r| [r.x, r.y, r.z]))
        };
        StandingArmPose {
            shoulder: link(0),
            upper_arm: link(1),
            lower_arm: link(2),
            hand: link(3),
            palm: character(rig, side, BASE_PALM),
            curls: BASE_FINGERS.map(Some),
            spread: [Some(0.0); 5],
        }
    })
}

/// Both sides' accepted arms, as the arm transaction commits a frame it could not improve.
fn accepted_plans(rig: &mut Rig, g: &mut Graph, from_body: bool) -> [ArmFrameSideCommit; 2] {
    Side::BOTH.map(|side| {
        let context = if from_body {
            *rig.arm_forward_context_from_updated_body(g, side)
                .expect("an arm context")
        } else {
            *rig.arm_forward_context(g, side).expect("an arm context")
        };
        let d = rig.arm_driver(side).expect("a constrained arm");
        ArmFrameSideCommit {
            q: d.accepted_q,
            forward: d.accepted_forward,
            context,
            curls: spec_of(&d.accepted_curls),
            spread: spec_of(&d.accepted_spread),
        }
    })
}

/// One constrained frame as Body and the arm transaction drive it, holding the accepted arms.
fn frame(rig: &mut Rig, g: &mut Graph) -> bool {
    rig.reset(g);
    rig.plant_legs(g, 0.0, 0.0, false);
    rig.capture_proposed_body_context(g, 0.0, 0.0);
    rig.apply_body_context(g, 1.0, 1.0, true);
    let plans = accepted_plans(rig, g, true);
    rig.commit_arm_frame(g, &plans, 0.0, 0.0, true)
}

fn passes(rig: &Rig) -> RigPasses {
    rig.passes
}

fn since(rig: &Rig, start: RigPasses) -> (usize, usize) {
    (
        rig.passes.full - start.full,
        rig.passes.skeleton - start.skeleton,
    )
}

/// Put a plain parent above the root, as a viewer's scene or a test's group does.
fn wrap_root(g: &mut Graph, position: [f64; 3], auto: bool, matrix: Option<[f64; 16]>) {
    g.set_ancestors(1);
    let r = &mut g.ancestors[0..RECORD];
    r.fill(0.0);
    r[0..3].copy_from_slice(&position);
    r[3..7].copy_from_slice(&[0.0, 0.0, 0.0, 1.0]);
    r[7..10].copy_from_slice(&[1.0; 3]);
    let identity = Mat4::default();
    r[13..29].copy_from_slice(&matrix.unwrap_or(identity.elements));
    r[29..45].copy_from_slice(&identity.elements);
    g.ancestor_flags[0] = flag::MATRIX_WORLD_AUTO_UPDATE
        | flag::MATRIX_WORLD_NEEDS_UPDATE
        | if auto { flag::MATRIX_AUTO_UPDATE } else { 0 };
}

fn rotate_ancestor_y(g: &mut Graph, angle: f64) {
    let mut q = Quat::new(
        g.ancestors[3],
        g.ancestors[4],
        g.ancestors[5],
        g.ancestors[6],
    );
    q.premultiply(Quat::default().set_from_axis_angle(&Vec3::new(0.0, 1.0, 0.0), angle));
    g.ancestors[3..7].copy_from_slice(&[q.x, q.y, q.z, q.w]);
}

fn turn_y(q: &Quat, angle: f64) -> Quat {
    let mut out = *Quat::default().set_from_axis_angle(&Vec3::new(0.0, 1.0, 0.0), angle);
    out.multiply(q);
    out
}

fn nudge(g: &mut Graph, b: u32, by: [f64; 3]) {
    let mut p = g.local_position(b);
    p.add(&v(by));
    g.set_local_position(b, &p);
}

// --- a profile bone at the root reads the mirrored ancestor as its parent ----------------

/// The hips slot on the root, the root under one turned, scaled and moved ancestor.
fn root_hips() -> (Graph, Rig) {
    build(|g, p| {
        no_legs(g, p);
        p.bones[BoneSlot::Hips as usize] = ROOT;
        wrap_root(g, [0.2, -0.1, 0.3], true, None);
        let mut q = Quat::default();
        q.set_from_axis_angle(&Vec3::new(0.0, 0.0, 1.0), 0.3);
        g.ancestors[3..7].copy_from_slice(&[q.x, q.y, q.z, q.w]);
        g.ancestors[7..10].copy_from_slice(&[2.0; 3]);
        g.update_world_matrix(ROOT, true, true, false);
    })
}

#[test]
fn turns_a_root_hips_in_the_frame_of_its_mirrored_ancestor() {
    let (mut g, mut rig) = root_hips();
    assert_eq!(g.three_parent_of(ROOT), Some(Parent::Ancestor(0)));
    let before = g.world_position(ROOT);
    let before_q = g.world_quaternion(ROOT);
    rig.plant_legs(&mut g, 0.0, core::f64::consts::PI / 2.0, false);
    g.update_matrix_world(ROOT, true);
    assert!(g.world_position(ROOT).distance_to(&before) < 1e-9);
    let mut expected = *Quat::default()
        .set_from_axis_angle(&Vec3::new(0.0, 1.0, 0.0), core::f64::consts::PI / 2.0);
    expected.multiply(&before_q);
    assert!(g.world_quaternion(ROOT).angle_to(&expected) < 1e-7);
}

#[test]
fn lifts_a_root_hips_along_world_up_through_its_mirrored_ancestor() {
    let (mut g, mut rig) = root_hips();
    let before = g.world_position(ROOT);
    rig.capture_proposed_body_context(&mut g, 0.05, 0.0);
    close(rig.apply_body_context(&mut g, 0.0, 1.0, false), 0.05, 12);
    let mut lifted = before;
    lifted.add(&Vec3::new(0.0, 0.05, 0.0));
    assert!(g.world_position(ROOT).distance_to(&lifted) < 1e-9);
}

// --- tests/rig/frame-refresh.test.ts ------------------------------------------------------

#[test]
fn leaves_no_matrix_of_a_frame_stale() {
    for legs in [true, false] {
        let (mut g, mut rig) = build(|g, p| {
            if !legs {
                no_legs(g, p);
            }
        });
        let poses = standing(&mut rig, &mut g);
        assert!(rig.bootstrap_standing_pose(&mut g, &poses));
        for _ in 0..4 {
            assert!(frame(&mut rig, &mut g));
            let played = matrices(&g);
            // Nothing the frame wrote was left with a stale world matrix.
            g.update_matrix_world(ROOT, true);
            assert_eq!(matrices(&g), played, "legs={legs}");
        }
    }
}

#[test]
fn commits_both_arms_with_one_scene_pass() {
    for legs in [true, false] {
        let (mut g, mut rig) = build(|g, p| {
            if !legs {
                no_legs(g, p);
            }
        });
        for _ in 0..3 {
            rig.reset(&mut g);
            rig.plant_legs(&mut g, 0.0, 0.0, false);
            rig.capture_proposed_body_context(&mut g, 0.0, 0.0);
            rig.apply_body_context(&mut g, 1.0, 1.0, true);
            let plans = accepted_plans(&mut rig, &mut g, true);
            let start = passes(&rig);
            assert!(rig.commit_arm_frame(&mut g, &plans, 0.0, 0.0, true));
            // With grounded legs the frame's plant covered the scene and the skeleton is all
            // the commit refreshes; without them it is one full pass.
            let expected = if legs { (0, 1) } else { (1, 0) };
            assert_eq!(since(&rig, start), expected, "legs={legs}");
        }
    }
}

#[test]
fn refreshes_a_planted_frame_with_the_plant_as_its_only_full_pass() {
    let (mut ga, mut actual) = plain();
    let (mut gb, mut reference) = plain();
    let hips = bone(&actual.p, BoneSlot::Hips);
    let head = bone(&actual.p, BoneSlot::Head);
    let mesh = ga.mesh_nodes[0];
    for g in [&mut ga, &mut gb] {
        for node in [ROOT, head, mesh] {
            g.set_plain_children(node, true);
        }
    }
    let flags = |g: &Graph| -> Vec<u8> {
        g.flags
            .iter()
            .map(|f| f & flag::MATRIX_WORLD_NEEDS_UPDATE)
            .collect()
    };
    for step in 0..4 {
        let start = passes(&actual);
        // Moved on even frames: the plant's pass catches the root, but leaves under the
        // subtrees a skeleton pass skips would miss it, so the refresh goes in full.
        let moved = step % 2 == 0;
        for (g, rig) in [(&mut ga, &mut actual), (&mut gb, &mut reference)] {
            if moved {
                let q = turn_y(&g.local_quaternion(ROOT), 0.05);
                g.set_local_quaternion(ROOT, &q);
                g.position[0] += 0.01;
            }
            rig.reset(g);
            rig.plant_legs(g, 0.0, 0.0, false);
            nudge(g, hips, [0.0, 0.001, 0.0]);
            let mut q = g.local_quaternion(head);
            q.multiply(Quat::default().set_from_axis_angle(&Vec3::new(1.0, 0.0, 0.0), 0.02));
            g.set_local_quaternion(head, &q);
        }
        actual.refresh_scene_once(&mut ga, true);
        gb.update_matrix_world(ROOT, true);
        // The plant's pass, then the refresh: in full after a move, else standing in for it.
        let expected = if moved { (2, 0) } else { (1, 1) };
        assert_eq!(since(&actual, start), expected, "step {step}");
        assert_eq!(matrices(&ga), matrices(&gb), "step {step}");
        assert_eq!(flags(&ga), flags(&gb), "step {step}");
        for node in [ROOT, head] {
            let n = node as usize;
            assert_eq!(ga.force[n], gb.force[n], "step {step} node {node}");
        }
    }
}

#[test]
fn refreshes_in_full_without_a_plant_to_rely_on() {
    for (legs, after_plant) in [(true, false), (false, true), (false, false)] {
        let (mut g, mut rig) = build(|g, p| {
            if !legs {
                no_legs(g, p);
            }
        });
        let start = passes(&rig);
        rig.refresh_scene_once(&mut g, after_plant);
        assert_eq!(
            since(&rig, start),
            (1, 0),
            "legs={legs} after_plant={after_plant}"
        );
    }
}

#[test]
fn plays_a_skeleton_refresh_as_full_passes_would() {
    let (mut ga, mut actual) = plain();
    let (mut gb, mut reference) = plain();
    // A side whose evaluation is not native keeps full passes everywhere.
    reference.custom_evaluator = [true, false];
    for _ in 0..8 {
        for g in [&mut ga, &mut gb] {
            // Moved between frames, as a viewer places the avatar: the plant's full pass
            // catches it.
            let q = turn_y(&g.local_quaternion(ROOT), 0.05);
            g.set_local_quaternion(ROOT, &q);
            g.position[0] += 0.01;
        }
        assert!(frame(&mut actual, &mut ga));
        assert!(frame(&mut reference, &mut gb));
        assert_eq!(matrices(&ga), matrices(&gb));
        assert_eq!(histories(&actual), histories(&reference));
    }
    assert!(actual.passes.skeleton >= 2 * 8);
    assert_eq!(reference.passes.skeleton, 0);
}

// --- tests/rig/body-context-matrices.test.ts ----------------------------------------------

#[test]
fn performs_only_the_necessary_full_root_passes() {
    for legs in [true, false] {
        let (mut g, mut rig) = build(|g, p| {
            if !legs {
                no_legs(g, p);
            }
        });
        rig.capture_proposed_body_context(&mut g, 0.0, 0.0);
        let start = passes(&rig);
        rig.apply_body_context(&mut g, 0.5, 1.0, false);
        assert_eq!(since(&rig, start), (1, 0), "legs={legs}");
        let start = passes(&rig);
        for side in Side::BOTH {
            assert!(
                rig.arm_forward_context_from_updated_body(&mut g, side)
                    .is_some()
            );
        }
        assert_eq!(since(&rig, start), (0, 0), "legs={legs}");
        assert!(rig.arm_forward_context(&mut g, Side::L).is_some());
        assert_eq!(since(&rig, start), (1, 0), "legs={legs}");
    }
}

#[test]
fn matches_eager_raw_matrices_and_accepted_history() {
    for (legs, scale, transformed) in [
        (true, 1.0, false),
        (true, 0.01, true),
        (false, 1.0, true),
        (false, 0.01, false),
    ] {
        let make = || {
            build(|g, p| {
                if !legs {
                    no_legs(g, p);
                }
                if scale != 1.0 {
                    centimetre(g);
                }
                if transformed {
                    g.position[0..3].copy_from_slice(&[0.3, 0.2, -0.4]);
                    let q = turn_y(&g.local_quaternion(ROOT), 0.4);
                    g.set_local_quaternion(ROOT, &q);
                    for s in &mut g.scale[0..3] {
                        *s *= 1.1;
                    }
                    wrap_root(g, [-0.1, 0.05, 0.2], true, None);
                }
                g.update_world_matrix(ROOT, true, true, false);
            })
        };
        let (mut ga, mut actual) = make();
        let (mut gb, mut reference) = make();
        reference.eager_plant = true;
        for (g, rig) in [(&mut ga, &mut actual), (&mut gb, &mut reference)] {
            let hips = bone(&rig.p, BoneSlot::Hips);
            nudge(g, hips, [0.0, 0.03 / scale, 0.0]);
            let chest = bone(&rig.p, BoneSlot::Chest);
            let mut q = g.local_quaternion(chest);
            q.multiply(Quat::default().set_from_axis_angle(&Vec3::new(1.0, 0.0, 0.0), 0.04));
            g.set_local_quaternion(chest, &q);
            rig.plant_legs(g, 0.03, 0.0, false);
            rig.capture_proposed_body_context(g, 0.03, 0.0);
        }
        let before = matrices(&ga);
        for alpha in [0.0, 0.25, 0.75, 1.0, 0.5, 0.0] {
            if transformed {
                for g in [&mut ga, &mut gb] {
                    g.position[0] += 0.01;
                    rotate_ancestor_y(g, 0.03);
                    g.ancestors[1] += 0.005;
                }
            }
            actual.apply_body_context(&mut ga, alpha, alpha, false);
            reference.apply_body_context(&mut gb, alpha, alpha, false);
            assert_eq!(matrices(&ga), matrices(&gb), "{legs} {scale} {transformed}");
            for side in Side::BOTH {
                let a = actual
                    .arm_forward_context_from_updated_body(&mut ga, side)
                    .copied();
                let b = reference.arm_forward_context(&mut gb, side).copied();
                assert_eq!(a, b, "{legs} {scale} {transformed} {side:?}");
                assert_eq!(snapshot(&actual, side), snapshot(&reference, side));
            }
            assert_eq!(matrices(&ga), matrices(&gb), "{legs} {scale} {transformed}");
        }
        assert_ne!(matrices(&ga), before);
    }
}

#[test]
fn retains_eager_equivalence_off_the_native_path() {
    for scenario in ["custom evaluator", "missing hips", "failed planting"] {
        let (mut ga, mut actual) = plain();
        let (mut gb, mut reference) = plain();
        reference.eager_plant = true;
        for (g, rig) in [(&mut ga, &mut actual), (&mut gb, &mut reference)] {
            rig.capture_proposed_body_context(g, 0.0, 0.0);
            match scenario {
                "custom evaluator" => rig.custom_evaluator[0] = true,
                "missing hips" => rig.p.bones[BoneSlot::Hips as usize] = NO_NODE,
                _ => {
                    let thigh = bone(&rig.p, BoneSlot::UpperLegL);
                    nudge(g, thigh, [10.0, 0.0, 0.0]);
                }
            }
            rig.apply_body_context(g, 0.5, 1.0, false);
        }
        let start = passes(&actual);
        let a = actual
            .arm_forward_context_from_updated_body(&mut ga, Side::L)
            .copied();
        let b = reference.arm_forward_context(&mut gb, Side::L).copied();
        assert_eq!(a, b, "{scenario}");
        assert_eq!(matrices(&ga), matrices(&gb), "{scenario}");
        if scenario != "failed planting" {
            assert_eq!(since(&actual, start).0, 1, "{scenario}");
        }
    }
}

// --- tests/rig/arm-solver-off.test.ts -------------------------------------------------------

#[test]
fn reports_nothing_when_both_drivers_build() {
    let (_, rig) = plain();
    assert!(rig.arm_driver(Side::L).is_some());
    assert!(rig.arm_driver(Side::R).is_some());
    assert!(rig.arm_solver_off.is_empty());
}

#[test]
fn names_each_side_and_the_calibration_that_refused_it() {
    let (_, rig) = build(|_, p| {
        let mut anatomy = JointTable::human();
        anatomy.wrist.flexion.max = [-1.3, 1.3];
        anatomy.wrist.deviation.max = [-0.9, 0.9];
        p.anatomy = Some(anatomy);
    });
    assert!(rig.arm_driver(Side::L).is_none());
    assert!(rig.arm_driver(Side::R).is_none());
    let refused = ArmSolverOffReason::Refused(DriverRefusal::Calibration(
        CalibrationRefusal::WristBeyondInverse,
    ));
    assert_eq!(
        rig.arm_solver_off,
        [
            ArmSolverOff {
                side: Side::L,
                reason: refused
            },
            ArmSolverOff {
                side: Side::R,
                reason: refused
            },
        ]
    );
}

// --- tests/motion/body/matrix-refresh.test.ts ---------------------------------------------

#[test]
fn reuses_the_completed_body_refresh_for_both_native_arm_readers() {
    let (mut g, mut rig) = plain();
    rig.capture_proposed_body_context(&mut g, 0.0, 0.0);
    let start = passes(&rig);
    rig.apply_body_context(&mut g, 1.0, 1.0, false);
    for side in Side::BOTH {
        assert!(
            rig.arm_forward_context_from_updated_body(&mut g, side)
                .is_some()
        );
        let (driver, anat) = rig.arm_driver_mut(side).expect("a native driver");
        driver.capture_volume_frame(&mut g, anat);
        assert_eq!(since(&rig, start), (1, 0), "{side:?}");
    }
}

// --- tests/motion/body/eye-compensation.test.ts --------------------------------------------

#[test]
fn reads_the_head_as_the_last_spine_commit_left_it() {
    let (mut g, mut rig) = plain();
    let head = bone(&rig.p, BoneSlot::Head);
    let rest = g.local_quaternion(head);
    rig.add_offset(OffsetSlot::Head, 0.01, 0.0, 0.0);
    rig.commit_spine(&mut g);
    rig.add_offset(OffsetSlot::Head, 0.02, 0.0, 0.0);
    rig.commit_spine(&mut g);
    let mut offset = Quat::default();
    assert!(rig.read_head_offset(&mut g, &mut offset));
    close(offset.angle_to(&Quat::default()), 0.03, 10);
    let mut moved = rest;
    moved.invert().multiply(&g.local_quaternion(head));
    close(moved.angle_to(&Quat::default()), 0.03, 10);
    // The eyes commit after it and leave the head where it is.
    let posed = g.local_quaternion(head);
    rig.commit_eyes(&mut g);
    assert_eq!(g.local_quaternion(head), posed);
}

// --- tests/motion/body/transaction.test.ts, the rig's half ---------------------------------

#[test]
fn starts_at_the_default_standing_pose_before_the_first_frame() {
    let (mut g, mut rig) = plain();
    let revision = rig.external_arm_revision();
    let wrists = Side::BOTH.map(|side| {
        let b = bone(&rig.p, BoneSlot::arm(ArmSlot::Hand, side));
        g.world_position(b)
    });
    let poses = standing(&mut rig, &mut g);
    assert!(rig.bootstrap_standing_pose(&mut g, &poses));
    for side in Side::BOTH {
        assert!(arm_matches_accepted(&rig, &mut g, side) < 1e-8, "{side:?}");
        let d = rig.arm_driver(side).unwrap();
        assert_eq!(d.accepted_curls, BASE_FINGERS);
        let f = d.accepted_forward;
        let pose = &poses[side as usize];
        assert!(f.u.angle_to(&pose.upper_arm) < 1e-7);
        assert!(f.l.angle_to(&pose.lower_arm) < 1e-7);
        assert!(f.h.angle_to(&pose.hand) < 1e-7);
        let hand = bone(&rig.p, BoneSlot::arm(ArmSlot::Hand, side));
        let wrist = g.world_position(hand);
        assert!(wrist.distance_to(&f.wrist) < 1e-7);
        assert!(wrists[side as usize].distance_to(&wrist) > 0.1);
    }
    assert_eq!(rig.external_arm_revision(), revision);
    // The claim is spent: a second Body leaves the pose alone.
    let arms = arm_quaternions(&g, &rig.p);
    assert!(!rig.bootstrap_standing_pose(&mut g, &poses));
    assert_eq!(arm_quaternions(&g, &rig.p), arms);
}

#[test]
fn reenables_from_the_closed_fist_rendered_with_limits_disabled() {
    let (mut g, mut rig) = plain();
    rig.set_limits_enabled(&mut g, false).unwrap();
    let fist = [Some(0.7), Some(0.92), Some(0.94), Some(0.95), Some(0.96)];
    rig.curl_hand_legacy(&mut g, Side::R, &fist, &EMPTY_SPEC);
    let fingers = finger_quaternions(&g, &rig.p);
    let revision = rig.external_arm_revision();
    rig.set_limits_enabled(&mut g, true).unwrap();
    assert!(rig.limits_enabled());
    assert_eq!(rig.external_arm_revision(), revision + 1);
    assert_eq!(finger_quaternions(&g, &rig.p), fingers);
    let d = rig.arm_driver(Side::R).unwrap();
    assert_eq!(d.accepted_curls, rig.accepted_arm_state(Side::R).curls);
    assert_eq!(d.accepted_spread, rig.accepted_arm_state(Side::R).spread);
    assert!(d.accepted_curls.iter().all(|&c| c > 0.5));
    assert!(arm_matches_accepted(&rig, &mut g, Side::R) < 1e-10);
}

/// Body's legacy frame: both arms through the legacy chain, then the frame's close.
fn legacy_frame(rig: &mut Rig, g: &mut Graph) {
    rig.reset(g);
    for side in Side::BOTH {
        let sign = if side == Side::R { 1.0 } else { -1.0 };
        let arm = [0.3 * sign, -0.94, 0.14];
        rig.aim_arm_legacy(g, side, &dirs(arm), 0.0, None, 1.0);
    }
    rig.finish_legacy_body_frame(g, 0.0, 0.0);
}

#[test]
fn uses_the_legacy_pair_through_live_rescale_then_reseeds_once() {
    let (mut g, mut rig) = plain();
    let revision = rig.external_arm_revision();
    let qs = Side::BOTH.map(|side| accepted_q(&rig, side));
    let states = Side::BOTH.map(|side| *rig.accepted_arm_state(side));
    g.position[0..3].copy_from_slice(&[0.13, -0.04, 0.07]);
    let q = turn_y(&g.local_quaternion(ROOT), 0.37);
    g.set_local_quaternion(ROOT, &q);
    assert!(rig.begin_body_arm_frame(&mut g));

    let scale = g.local_scale(ROOT);
    let mut larger = scale;
    larger.multiply_scalar(1.2);
    g.set_local_scale(ROOT, &larger);
    assert!(!rig.begin_body_arm_frame(&mut g));
    rig.set_limits_enabled(&mut g, false).unwrap();
    assert_eq!(rig.set_limits_enabled(&mut g, true), Ok(()));
    assert!(rig.limits_enabled());
    assert_eq!(Side::BOTH.map(|side| accepted_q(&rig, side)), qs);
    assert_eq!(Side::BOTH.map(|side| *rig.accepted_arm_state(side)), states);
    assert_eq!(rig.external_arm_revision(), revision);

    legacy_frame(&mut rig, &mut g);
    assert_eq!(rig.external_arm_revision(), revision);

    g.set_local_scale(ROOT, &scale);
    assert!(!rig.begin_body_arm_frame(&mut g));
    legacy_frame(&mut rig, &mut g);
    assert_eq!(rig.external_arm_revision(), revision + 1);
    for side in Side::BOTH {
        assert!(arm_matches_accepted(&rig, &mut g, side) < 1e-10, "{side:?}");
    }
    assert!(rig.begin_body_arm_frame(&mut g));
    legacy_frame(&mut rig, &mut g);
    assert_eq!(rig.external_arm_revision(), revision + 1);
}

// --- tests/motion/body/leg-transport.test.ts, the rig's half -------------------------------

#[test]
fn separates_world_up_lift_from_articulation() {
    for scale in [1.0, 0.01] {
        let (mut g, mut rig) = build(|g, _| {
            if scale != 1.0 {
                centimetre(g);
            }
        });
        let at = |g: &mut Graph, rig: &Rig, slot: BoneSlot| g.world_position(bone(&rig.p, slot));
        let before = at(&mut g, &rig, BoneSlot::Hips);
        let feet = [BoneSlot::FootL, BoneSlot::FootR].map(|f| at(&mut g, &rig, f));
        let lift = 0.06;
        let hips = bone(&rig.p, BoneSlot::Hips);
        nudge(&mut g, hips, [0.0, lift / scale, 0.0]);
        rig.plant_legs(&mut g, lift, 0.0, false);
        rig.capture_proposed_body_context(&mut g, lift, 0.0);
        for step in 0..=20 {
            let progress = f64::from(step) / 20.0;
            close(
                rig.apply_body_context(&mut g, 0.0, progress, false),
                lift * progress,
                12,
            );
            let up = Vec3::new(0.0, lift * progress, 0.0);
            let mut want = before;
            want.add(&up);
            assert!(at(&mut g, &rig, BoneSlot::Hips).distance_to(&want) < 1e-7);
            for (k, f) in [BoneSlot::FootL, BoneSlot::FootR].iter().enumerate() {
                let mut want = feet[k];
                want.add(&up);
                assert!(at(&mut g, &rig, *f).distance_to(&want) < 1e-7, "{scale}");
            }
        }
    }
}

#[test]
fn commits_signed_transport_with_unchanged_accepted_joints_and_self_clearances() {
    for lift in [0.06, -0.03] {
        let (mut g, mut rig) = plain();
        let poses = standing(&mut rig, &mut g);
        assert!(rig.bootstrap_standing_pose(&mut g, &poses));
        let saved = Side::BOTH.map(|side| {
            let context = *rig.arm_forward_context(&mut g, side).unwrap();
            let knuckle = rig.last_accepted_hand_pose(side).unwrap().knuckle;
            let (d, anat) = rig.arm_driver_mut(side).unwrap();
            d.capture_volume_frame(&mut g, anat);
            let (q, curls, spread) = (d.accepted_q, d.accepted_curls, d.accepted_spread);
            assert!(d.validate_locked_pose(
                anat,
                &q,
                &context,
                &spec_of(&curls),
                &spec_of(&spread),
                DriverOutput::Bridge,
            ));
            let rows: Vec<(bool, f64)> = d
                .bridge_output
                .clearances
                .iter()
                .map(|r| (r.valid, r.distance))
                .collect();
            (q, curls, spread, d.accepted_forward.wrist, knuckle, rows)
        });
        let hips = bone(&rig.p, BoneSlot::Hips);
        nudge(&mut g, hips, [0.0, lift, 0.0]);
        rig.plant_legs(&mut g, lift, 0.0, false);
        rig.capture_proposed_body_context(&mut g, lift, 0.0);
        for step in 0..=20 {
            rig.apply_body_context(&mut g, 0.0, f64::from(step) / 20.0, false);
            for side in Side::BOTH {
                let (q, curls, spread, _, _, rows) = &saved[side as usize];
                let context = *rig.arm_forward_context(&mut g, side).unwrap();
                let (d, anat) = rig.arm_driver_mut(side).unwrap();
                d.capture_volume_frame(&mut g, anat);
                assert!(d.validate_locked_pose(
                    anat,
                    q,
                    &context,
                    &spec_of(curls),
                    &spec_of(spread),
                    DriverOutput::Bridge,
                ));
                for (row, (valid, distance)) in d.bridge_output.clearances.iter().zip(rows) {
                    assert_eq!(row.valid, *valid);
                    if row.valid {
                        close(row.distance, *distance, 10);
                    }
                }
            }
        }
        assert!(rig.commit_arm_transport(&mut g, lift, 0.0, false));
        let delta = Vec3::new(0.0, lift, 0.0);
        for side in Side::BOTH {
            let (q, curls, spread, wrist, knuckle, _) = &saved[side as usize];
            let d = rig.arm_driver(side).unwrap();
            assert_eq!(d.accepted_q, *q);
            assert_eq!(d.accepted_curls, *curls);
            assert_eq!(d.accepted_spread, *spread);
            let mut moved = *wrist;
            moved.add(&delta);
            assert!(d.accepted_forward.wrist.distance_to(&moved) < 1e-10);
            let accepted = d.accepted_forward.wrist;
            let hand = bone(&rig.p, BoneSlot::arm(ArmSlot::Hand, side));
            assert!(g.world_position(hand).distance_to(&accepted) < 1e-10);
            let mut moved = *knuckle;
            moved.add(&delta);
            let sensed = rig.last_accepted_hand_pose(side).unwrap().knuckle;
            assert!(sensed.distance_to(&moved) < 1e-10);
            assert_eq!(rig.accepted_arm_state(side).curls, *curls);
        }
        assert!(!rig.commit_arm_transport(&mut g, lift, 0.0, false));
        // The accepted body snapshot now owns the transported frame as well.
        rig.apply_body_context(&mut g, 0.0, 0.0, false);
        for side in Side::BOTH {
            let mut moved = saved[side as usize].3;
            moved.add(&delta);
            let hand = bone(&rig.p, BoneSlot::arm(ArmSlot::Hand, side));
            assert!(g.world_position(hand).distance_to(&moved) < 1e-10);
        }
        nudge(&mut g, hips, [0.0, -lift, 0.0]);
        rig.plant_legs(&mut g, 0.0, 0.0, false);
        rig.capture_proposed_body_context(&mut g, 0.0, 0.0);
        assert!(rig.commit_arm_transport(&mut g, 0.0, 0.0, false));
        for side in Side::BOTH {
            let hand = bone(&rig.p, BoneSlot::arm(ArmSlot::Hand, side));
            assert!(g.world_position(hand).distance_to(&saved[side as usize].3) < 1e-10);
        }
    }
}

#[test]
fn rejects_transport_with_a_replaced_native_evaluator() {
    let (mut g, mut rig) = plain();
    let hips = bone(&rig.p, BoneSlot::Hips);
    nudge(&mut g, hips, [0.0, 0.04, 0.0]);
    rig.plant_legs(&mut g, 0.04, 0.0, false);
    rig.capture_proposed_body_context(&mut g, 0.04, 0.0);
    rig.custom_evaluator[0] = true;
    let before = g.world_position(hips);
    let q = accepted_q(&rig, Side::L);
    assert!(!rig.commit_arm_transport(&mut g, 0.04, 0.0, false));
    assert_eq!(g.world_position(hips).distance_to(&before), 0.0);
    assert_eq!(accepted_q(&rig, Side::L), q);
}

#[test]
fn rejects_signed_transport_before_accepted_history_changes() {
    // A head detached from the hips and a finger carried by a foot are hierarchy changes in
    // TS; here the profile names a node outside the hips' carry instead.
    for problem in ["detached head", "finger below leg", "failed leg solve"] {
        let (mut g, mut rig) = plain();
        let q = accepted_q(&rig, Side::L);
        let wrist = rig.arm_driver(Side::L).unwrap().accepted_forward.wrist;
        let hips = bone(&rig.p, BoneSlot::Hips);
        nudge(&mut g, hips, [0.0, 0.03, 0.0]);
        rig.plant_legs(&mut g, 0.03, 0.0, false);
        rig.capture_proposed_body_context(&mut g, 0.03, 0.0);
        match problem {
            "detached head" => rig.p.bones[BoneSlot::Head as usize] = ROOT,
            "finger below leg" => {
                let foot = bone(&rig.p, BoneSlot::FootL);
                rig.p.finger_bones[Finger::Middle as usize][0] = foot;
            }
            _ => {
                // The lateral offset exceeds the leg's reach at every possible pelvis
                // height. This exercises the real supported solver's failure result.
                let thigh = bone(&rig.p, BoneSlot::UpperLegL);
                nudge(&mut g, thigh, [10.0, 0.0, 0.0]);
            }
        }
        assert!(
            !rig.commit_arm_transport(&mut g, 0.03, 0.0, false),
            "{problem}"
        );
        assert_eq!(accepted_q(&rig, Side::L), q, "{problem}");
        let now = rig.arm_driver(Side::L).unwrap().accepted_forward.wrist;
        assert_eq!(now.distance_to(&wrist), 0.0, "{problem}");
    }
}

#[test]
fn reconstructs_the_same_pre_plant_candidate_after_repeated_capture_and_retries() {
    let (mut g, mut rig) = plain();
    let hips = bone(&rig.p, BoneSlot::Hips);
    nudge(&mut g, hips, [0.03, -0.03, 0.0]);
    rig.plant_legs(&mut g, 0.0, 0.0, false);
    rig.capture_proposed_body_context(&mut g, 0.0, 0.0);
    rig.apply_body_context(&mut g, 1.0, 1.0, false);
    let expected = g.world_position(hips);
    for _ in 0..5 {
        rig.capture_proposed_body_context(&mut g, 0.0, 0.0);
        rig.apply_body_context(&mut g, 0.5, 1.0, false);
        rig.apply_body_context(&mut g, 1.0, 1.0, false);
        assert!(g.world_position(hips).distance_to(&expected) < 1e-12);
    }
}

// --- tests/rig/fingers.test.ts, the legacy splay ------------------------------------------

#[test]
fn keeps_the_splay_it_records_on_the_legacy_path() {
    const EXACT: f64 = 1e-9;
    let (mut g, mut rig) = plain();
    let knuckle = rig.p.finger(Finger::Index, Side::R)[0];
    let index = |amount: f64| {
        let mut spec = EMPTY_SPEC;
        spec[Finger::Index as usize] = Some(amount);
        spec
    };
    rig.set_limits_enabled(&mut g, false).unwrap();
    rig.curl_hand(&mut g, Side::R, &index(0.8), &EMPTY_SPEC);
    let unsplayed = g.local_quaternion(knuckle);
    rig.curl_hand(&mut g, Side::R, &index(0.8), &index(0.3));
    let splayed = g.local_quaternion(knuckle);
    // Positive control: the splay is visible on this knuckle.
    assert!(splayed.angle_to(&unsplayed) > 1e-3);

    rig.curl_hand(&mut g, Side::R, &index(0.4), &index(0.3));
    rig.curl_finger(&mut g, Finger::Index, Side::R, 0.8);
    assert!(g.local_quaternion(knuckle).angle_to(&splayed) < EXACT);
    let recorded = *rig.arm_state_for_body_initialization(&mut g, Side::R);
    assert_eq!(recorded.curls[Finger::Index as usize], 0.8);
    assert_eq!(recorded.spread[Finger::Index as usize], 0.3);

    // Re-enabling re-seeds the constrained arm from the record.
    rig.set_limits_enabled(&mut g, true).unwrap();
    assert!(g.local_quaternion(knuckle).angle_to(&splayed) < 1e-6);
}

// --- tests/rig/arm-static.test.ts ---------------------------------------------------------

#[test]
fn restores_the_clavicle_and_driver_when_an_aim_is_invalid() {
    let (mut g, mut rig) = plain();
    let arms = arm_quaternions(&g, &rig.p);
    let before = snapshot(&rig, Side::R);
    let revision = rig.external_arm_revision();
    assert!(!rig.aim_arm(&mut g, Side::R, &dirs([f64::NAN, 0.2, 0.9]), 0.0, None, 1.0));
    assert_eq!(arm_quaternions(&g, &rig.p), arms);
    assert_eq!(snapshot(&rig, Side::R), before);
    assert_eq!(rig.external_arm_revision(), revision);
}

#[test]
fn does_not_partially_reenable_when_the_second_arm_cannot_be_seeded() {
    let (mut g, mut rig) = plain();
    rig.set_limits_enabled(&mut g, false).unwrap();
    rig.aim_arm(&mut g, Side::L, &dirs([-0.42, -0.79, 0.44]), 0.0, None, 1.0);
    let arms = arm_quaternions(&g, &rig.p);
    let qs = Side::BOTH.map(|side| accepted_q(&rig, side));
    let revision = rig.external_arm_revision();
    let states = Side::BOTH.map(|side| *rig.accepted_arm_state(side));
    // The left arm preflights first and mutates its driver's temporary seed.
    // The right context then fails, exercising rollback after partial staging.
    rig.p.limb[Side::R as usize].upper = Some(0.0);
    assert_eq!(
        rig.set_limits_enabled(&mut g, true),
        Err(LimitsRefusal::NoFeasiblePose)
    );
    assert!(!rig.limits_enabled());
    assert_eq!(arm_quaternions(&g, &rig.p), arms);
    assert_eq!(Side::BOTH.map(|side| accepted_q(&rig, side)), qs);
    assert_eq!(rig.external_arm_revision(), revision);
    assert_eq!(Side::BOTH.map(|side| *rig.accepted_arm_state(side)), states);
}

#[test]
fn reenables_from_the_displayed_pose_and_publishes_one_revision() {
    let (mut g, mut rig) = plain();
    rig.set_limits_enabled(&mut g, false).unwrap();
    rig.aim_arm(&mut g, Side::R, &dirs([0.38, -0.79, 0.48]), 0.0, None, 1.0);
    let revision = rig.external_arm_revision();
    rig.set_limits_enabled(&mut g, true).unwrap();
    assert!(rig.limits_enabled());
    assert_eq!(rig.external_arm_revision(), revision + 1);
    assert!(accepted_q(&rig, Side::R).iter().all(|v| v.is_finite()));
    let hand = bone(&rig.p, BoneSlot::HandR);
    g.update_world_matrix(hand, true, false, false);
    let d = rig.arm_driver(Side::R).unwrap();
    assert!(
        g.world_quaternion(hand)
            .angle_to(&d.accepted_forward.hand_world)
            < 1e-8
    );
    assert!(d.output.max_violation <= 2e-10);
}

#[test]
fn refreshes_a_moved_ancestor_and_rejects_an_equal_length_shear() {
    let (mut g, mut rig) = plain();
    let q = accepted_q(&rig, Side::R);
    let revision = rig.external_arm_revision();
    // Leave the ancestor's world stale: the support check must refresh the external chain.
    wrap_root(&mut g, [0.2, -0.1, 0.07], true, None);
    rotate_ancestor_y(&mut g, 0.41);
    assert!(rig.begin_body_arm_frame(&mut g));

    // The first two columns both have unit length, but their dot product is 0.1.
    // A scale-only check would accept this shear and the calibrated FK would not.
    let shear = [
        0.9949874371,
        0.1,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ];
    g.ancestors[13..29].copy_from_slice(&shear);
    g.ancestor_flags[0] = flag::MATRIX_WORLD_AUTO_UPDATE | flag::MATRIX_WORLD_NEEDS_UPDATE;
    assert!(!rig.begin_body_arm_frame(&mut g));

    rig.set_limits_enabled(&mut g, false).unwrap();
    assert_eq!(rig.set_limits_enabled(&mut g, true), Ok(()));
    assert!(rig.limits_enabled());
    assert_eq!(accepted_q(&rig, Side::R), q);
    assert_eq!(rig.external_arm_revision(), revision);

    // The legacy chain takes the aim: the accepted history is not touched by it.
    assert!(rig.aim_arm(&mut g, Side::R, &dirs([0.38, -0.79, 0.48]), 0.0, None, 1.0));
    assert_eq!(accepted_q(&rig, Side::R), q);
    assert_eq!(rig.external_arm_revision(), revision + 1);
}

#[test]
fn uses_the_legacy_frame_for_nonuniform_scale_and_reflection() {
    for scale in [[1.0, 1.1, 1.0], [-1.0, 1.0, 1.0]] {
        let (mut g, mut rig) = plain();
        g.set_local_scale(ROOT, &v(scale));
        assert!(!rig.begin_body_arm_frame(&mut g));
        assert!(rig.limits_enabled());
    }
}

#[test]
fn does_not_replace_an_official_static_pose_when_body_bootstraps() {
    let (mut g, mut rig) = plain();
    let curls = [Some(0.2), Some(0.3), Some(0.4), Some(0.5), Some(0.6)];
    assert!(rig.aim_arm(&mut g, Side::R, &dirs([0.38, -0.79, 0.48]), 0.0, None, 1.0));
    assert!(rig.curl_hand(&mut g, Side::R, &curls, &EMPTY_SPEC));
    let revision = rig.external_arm_revision();
    let arms = arm_quaternions(&g, &rig.p);
    let fingers = finger_quaternions(&g, &rig.p);
    let states = Side::BOTH.map(|side| *rig.accepted_arm_state(side));
    let poses = standing(&mut rig, &mut g);
    assert!(!rig.bootstrap_standing_pose(&mut g, &poses));
    assert_eq!(rig.external_arm_revision(), revision);
    assert_eq!(arm_quaternions(&g, &rig.p), arms);
    assert_eq!(finger_quaternions(&g, &rig.p), fingers);
    assert_eq!(Side::BOTH.map(|side| *rig.accepted_arm_state(side)), states);
}

#[test]
fn consumes_the_bootstrap_claim_and_rolls_back_both_shoulders_on_a_failed_preflight() {
    let (mut g, mut rig) = plain();
    let arms = arm_quaternions(&g, &rig.p);
    let fingers = finger_quaternions(&g, &rig.p);
    let qs = Side::BOTH.map(|side| accepted_q(&rig, side));
    let revision = rig.external_arm_revision();
    let poses = standing(&mut rig, &mut g);
    let length = rig.p.limb[Side::R as usize].upper;
    rig.p.limb[Side::R as usize].upper = Some(0.0);
    assert!(!rig.bootstrap_standing_pose(&mut g, &poses));
    assert_eq!(arm_quaternions(&g, &rig.p), arms);
    assert_eq!(finger_quaternions(&g, &rig.p), fingers);
    assert_eq!(Side::BOTH.map(|side| accepted_q(&rig, side)), qs);
    assert_eq!(rig.external_arm_revision(), revision);

    rig.p.limb[Side::R as usize].upper = length;
    assert!(!rig.bootstrap_standing_pose(&mut g, &poses));
    assert_eq!(arm_quaternions(&g, &rig.p), arms);
    assert_eq!(finger_quaternions(&g, &rig.p), fingers);
    assert_eq!(rig.external_arm_revision(), revision);
}

#[test]
fn preserves_the_current_pose_when_the_first_bootstrap_cannot_run() {
    for case in ["limits disabled", "unsupported live scale"] {
        let (mut g, mut rig) = plain();
        if case == "limits disabled" {
            rig.set_limits_enabled(&mut g, false).unwrap();
        } else {
            g.set_local_scale(ROOT, &Vec3::new(1.1, 1.0, 1.0));
        }
        let arms = arm_quaternions(&g, &rig.p);
        let fingers = finger_quaternions(&g, &rig.p);
        let revision = rig.external_arm_revision();
        let poses = standing(&mut rig, &mut g);
        assert!(!rig.bootstrap_standing_pose(&mut g, &poses), "{case}");
        assert_eq!(arm_quaternions(&g, &rig.p), arms, "{case}");
        assert_eq!(finger_quaternions(&g, &rig.p), fingers, "{case}");
        assert_eq!(rig.external_arm_revision(), revision, "{case}");
    }
}

// --- tests/rig/arm-twists-lifecycle.test.ts, the rig's half --------------------------------

fn sideways(side: Side) -> [Option<Vec3>; 4] {
    let sign = if side == Side::L { -1.0 } else { 1.0 };
    [Some(Vec3::new(sign, 0.0, 0.0)); 4]
}

/// The profile's bones as posed, and what the rig accepted, sensed and measured.
fn canonical(rig: &mut Rig, g: &mut Graph) -> Vec<u64> {
    g.update_matrix_world(ROOT, true);
    let mut out = Vec::new();
    let nodes: Vec<u32> = rig
        .p
        .bones
        .iter()
        .chain(rig.p.finger_bones.iter().flatten())
        .copied()
        .filter(|&b| b != NO_NODE)
        .collect();
    for b in nodes {
        let i = b as usize;
        out.extend(bits(&g.position[3 * i..3 * i + 3]));
        out.extend(bits(&g.quaternion[4 * i..4 * i + 4]));
        out.extend(bits(&g.scale[3 * i..3 * i + 3]));
        out.extend(bits(&g.matrix[16 * i..16 * i + 16]));
        out.extend(bits(&g.matrix_world[16 * i..16 * i + 16]));
    }
    for side in Side::BOTH {
        let mut v = Vec::new();
        let s = rig.accepted_arm_state(side);
        for d in &s.directions {
            v.extend(d);
        }
        v.extend(s.palm);
        v.extend(s.curls);
        v.extend(s.spread);
        v.push(s.forearm_roll);
        if let Some(d) = snapshot(rig, side) {
            v.extend(d.q);
            v.extend(d.curls);
            v.extend(d.spread);
            v.push(d.roll_history);
        }
        for p in rig.finger_shape(side) {
            v.extend([p.x, p.y, p.z]);
        }
        if let Some(rows) = rig.measure(g, side) {
            for r in rows {
                v.extend([r.deg, r.strain]);
            }
        }
        out.extend(bits(&v));
    }
    out.push(rig.external_arm_revision());
    out
}

#[test]
fn stages_the_legacy_roll_and_resets_the_helpers_after_the_legacy_frame() {
    for side in Side::BOTH {
        let (mut g, mut rig) = plain();
        rig.set_limits_enabled(&mut g, false).unwrap();
        let upper = rig.p.arm_twists[side as usize].unwrap();
        let lower = rig.p.arm_twists[2 + side as usize].unwrap();
        let upper_rest = g.local_quaternion(upper.helper);
        let lower_rest = g.local_quaternion(lower.helper);
        let angle = 80.0 * (core::f64::consts::PI / 180.0);
        let axis = rest_dir(&rig.p, BoneSlot::arm(ArmSlot::LowerArm, side));
        let mut palm = rig.palm_local()[side as usize].unwrap();
        palm.apply_axis_angle(&axis, angle);
        rig.aim_arm_legacy(&mut g, side, &sideways(side), 0.0, Some(&palm), 1.0);
        let twist = |share: f64, rest: &Quat| {
            let mut q = *Quat::default().set_from_axis_angle(&axis, angle * share);
            *q.multiply(rest)
        };
        assert!(
            g.local_quaternion(upper.helper)
                .angle_to(&twist(0.3, &upper_rest))
                < 1e-7
        );
        assert!(
            g.local_quaternion(lower.helper)
                .angle_to(&twist(0.2, &lower_rest))
                < 1e-7
        );
        rig.finish_legacy_body_frame(&mut g, 0.0, 0.0);
        rig.reset(&mut g);
        assert_eq!(g.local_quaternion(upper.helper), upper_rest);
        assert_eq!(g.local_quaternion(lower.helper), lower_rest);
    }
}

#[test]
fn keeps_primary_and_finger_transforms_identical_with_and_without_helpers() {
    for constrained in [false, true] {
        let (mut ga, mut actual) = plain();
        let (mut gb, mut control) = build(|_, p| p.arm_twists = [None; 4]);
        for (g, rig) in [(&mut ga, &mut actual), (&mut gb, &mut control)] {
            rig.set_limits_enabled(g, constrained).unwrap();
            let poses = standing(rig, g);
            rig.bootstrap_standing_pose(g, &poses);
        }
        assert_eq!(
            canonical(&mut actual, &mut ga),
            canonical(&mut control, &mut gb)
        );
        for (g, rig) in [(&mut ga, &mut actual), (&mut gb, &mut control)] {
            let mut d = sideways(Side::R);
            d[2] = Some(Vec3::new(0.8, -0.2, 0.4));
            d[3] = Some(Vec3::new(0.6, 0.1, 0.7));
            rig.aim_arm(g, Side::R, &d, 0.8, None, 1.0);
            let mut curls = EMPTY_SPEC;
            curls[Finger::Index as usize] = Some(0.8);
            curls[Finger::Little as usize] = Some(0.2);
            rig.curl_hand(g, Side::R, &curls, &EMPTY_SPEC);
        }
        assert_eq!(
            canonical(&mut actual, &mut ga),
            canonical(&mut control, &mut gb),
            "constrained={constrained}"
        );
    }
}

#[test]
fn accepts_bootstrap_static_and_paired_success_but_never_staging_or_rejection() {
    use TwistCall::{Accept, Stage};
    let (mut g, mut rig) = plain();
    let poses = standing(&mut rig, &mut g);
    rig.twist_calls.clear();
    assert!(rig.bootstrap_standing_pose(&mut g, &poses));
    let accepted: Vec<_> = rig
        .twist_calls
        .iter()
        .filter(|c| matches!(c, Accept(_)))
        .copied()
        .collect();
    assert_eq!(accepted, [Accept(Side::L), Accept(Side::R)]);

    rig.twist_calls.clear();
    let forward = rig.arm_driver(Side::R).unwrap().accepted_forward;
    assert!(rig.stage_arm_forward(&mut g, Side::R, &forward, &EMPTY_SPEC, &EMPTY_SPEC));
    assert_eq!(rig.twist_calls, [Stage(Side::R)]);

    rig.twist_calls.clear();
    assert!(!rig.aim_arm(&mut g, Side::R, &dirs([f64::NAN, 0.0, 0.0]), 0.0, None, 1.0));
    assert!(!rig.twist_calls.iter().any(|c| matches!(c, Accept(_))));

    rig.twist_calls.clear();
    let mut index = EMPTY_SPEC;
    index[Finger::Index as usize] = Some(0.2);
    assert!(rig.curl_hand(&mut g, Side::R, &index, &EMPTY_SPEC));
    assert_eq!(rig.twist_calls.last(), Some(&Accept(Side::R)));
    assert_eq!(
        rig.twist_calls
            .iter()
            .filter(|c| matches!(c, Accept(_)))
            .count(),
        1
    );

    let plans = accepted_plans(&mut rig, &mut g, false);
    rig.twist_calls.clear();
    assert!(rig.commit_arm_frame(&mut g, &plans, 0.0, 0.0, false));
    assert_eq!(
        rig.twist_calls[rig.twist_calls.len() - 2..],
        [Accept(Side::L), Accept(Side::R)]
    );

    rig.twist_calls.clear();
    rig.p.bones[BoneSlot::HandR as usize] = NO_NODE;
    assert!(!rig.commit_arm_frame(&mut g, &plans, 0.0, 0.0, false));
    assert!(rig.twist_calls.is_empty());
}

#[test]
fn does_not_accept_a_failed_bootstrap_or_limit_reentry_preflight() {
    use TwistCall::Accept;
    let (mut g, mut rig) = plain();
    let poses = standing(&mut rig, &mut g);
    rig.twist_calls.clear();
    rig.p.limb[Side::R as usize].upper = Some(0.0);
    assert!(!rig.bootstrap_standing_pose(&mut g, &poses));
    assert!(!rig.twist_calls.iter().any(|c| matches!(c, Accept(_))));
    rig.set_limits_enabled(&mut g, false).unwrap();
    assert!(rig.set_limits_enabled(&mut g, true).is_err());
    assert!(!rig.twist_calls.iter().any(|c| matches!(c, Accept(_))));
    // A completed legacy frame is accepted even if constrained re-seeding cannot succeed.
    rig.finish_legacy_body_frame(&mut g, 0.0, 0.0);
    assert_eq!(rig.twist_calls, [Accept(Side::L), Accept(Side::R)]);
}

#[test]
fn stages_signed_transport_without_accepting_helper_history() {
    use TwistCall::Stage;
    for lift in [0.02, -0.02] {
        let (mut g, mut rig) = plain();
        let poses = standing(&mut rig, &mut g);
        assert!(rig.bootstrap_standing_pose(&mut g, &poses));
        let helper = rig.p.arm_twists[3].unwrap().helper;
        let before = g.world_position(helper);
        let q = accepted_q(&rig, Side::R);
        let hips = bone(&rig.p, BoneSlot::Hips);
        nudge(&mut g, hips, [0.0, lift, 0.0]);
        rig.plant_legs(&mut g, lift, 0.0, false);
        rig.capture_proposed_body_context(&mut g, lift, 0.0);
        rig.twist_calls.clear();
        assert!(rig.commit_arm_transport(&mut g, lift, 0.0, false));
        assert_eq!(rig.twist_calls, [Stage(Side::L), Stage(Side::R)]);
        assert_eq!(accepted_q(&rig, Side::R), q);
        let mut moved = before;
        moved.add(&Vec3::new(0.0, lift, 0.0));
        assert!(g.world_position(helper).distance_to(&moved) < 1e-10);
        rig.twist_calls.clear();
        assert!(!rig.commit_arm_transport(&mut g, lift, 0.0, false));
        assert!(rig.twist_calls.is_empty());
    }
}

#[test]
fn stages_finger_clearance_and_accepts_external_legacy_writes() {
    use TwistCall::{Accept, Stage};
    let (mut g, mut rig) = plain();
    rig.set_limits_enabled(&mut g, false).unwrap();
    rig.twist_calls.clear();
    let mut index = EMPTY_SPEC;
    index[Finger::Index as usize] = Some(0.9);
    rig.curl_hand_legacy(&mut g, Side::R, &index, &EMPTY_SPEC);
    assert_eq!(rig.twist_calls, [Stage(Side::R)]);
    rig.twist_calls.clear();
    rig.p.bones[BoneSlot::UpperArmR as usize] = NO_NODE;
    index[Finger::Index as usize] = Some(0.5);
    rig.curl_hand(&mut g, Side::R, &index, &EMPTY_SPEC);
    assert_eq!(
        rig.twist_calls
            .iter()
            .filter(|c| matches!(c, Accept(_)))
            .copied()
            .collect::<Vec<_>>(),
        [Accept(Side::R)]
    );
    rig.twist_calls.clear();
    rig.finish_legacy_body_frame(&mut g, 0.0, 0.0);
    assert_eq!(rig.twist_calls, [Accept(Side::L), Accept(Side::R)]);
}

/// `tests/corpora/rig-battery-*`: every call the director's layers make into the base
/// avatar's TS `Rig`, its anatomy, its face and its arm drivers through a few short scripts,
/// with what the other layers did to the tree in between, replayed on the port. The inputs
/// are a fixed golden; changed hash pairs are re-recorded through `replay_recording`.
pub(crate) mod battery;
