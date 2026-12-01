//! `tests/rig/{legs,legs-soft,legs-turn}.test.ts`, on the base avatar. Its legs are the
//! synthetic rig's; the variants the TS builds with options are made here by editing the
//! graph before the solver is created.
use super::*;
use crate::anatomy::joints::JointTable;
use crate::math::f::acos;
use crate::math::{Mat4, clamp};
use crate::rig::Rig;
use crate::rig::testkit::{
    avatar, bone, centimetre, close, euler, rest_of, rest_table, with_frame_above_hips,
};
use crate::scene::graph::NO_NODE;
use core::f64::consts::PI;

const CLOSE: f64 = 1e-8;
const CORE: [BoneSlot; 6] = [
    BoneSlot::UpperLegL,
    BoneSlot::LowerLegL,
    BoneSlot::FootL,
    BoneSlot::UpperLegR,
    BoneSlot::LowerLegR,
    BoneSlot::FootR,
];
const SLOTS: [BoneSlot; 7] = [
    BoneSlot::Hips,
    BoneSlot::UpperLegL,
    BoneSlot::LowerLegL,
    BoneSlot::FootL,
    BoneSlot::UpperLegR,
    BoneSlot::LowerLegR,
    BoneSlot::FootR,
];
const FEET: [BoneSlot; 2] = [BoneSlot::FootL, BoneSlot::FootR];

fn create(g: &mut Graph, p: &Profile) -> Option<GroundedLegs> {
    let rest = rest_table(g);
    GroundedLegs::create(p, g, &rest_of(&rest))
}

struct Setup {
    g: Graph,
    p: Profile,
    solver: GroundedLegs,
}

fn setup() -> Setup {
    let (mut g, p) = avatar();
    let solver = create(&mut g, &p).expect("synthetic standing legs were not accepted");
    Setup { g, p, solver }
}

fn at(g: &mut Graph, p: &Profile, slot: BoneSlot) -> Vec3 {
    g.world_position(bone(p, slot))
}

fn update(g: &mut Graph) {
    g.update_matrix_world(ROOT, true);
}

fn nudge(g: &mut Graph, b: u32, x: f64, y: f64, z: f64) {
    let mut v = g.local_position(b);
    v.add(&Vec3::new(x, y, z));
    g.set_local_position(b, &v);
}

fn root_relative_q(g: &Graph, value: u32) -> Quat {
    let mut m = g.current_matrix_world(ROOT);
    m.invert().multiply(&g.current_matrix_world(value));
    let mut q = Quat::default();
    m.decompose(&mut Vec3::default(), &mut q, &mut Vec3::default());
    *q.normalize()
}

fn knee_angle(g: &mut Graph, p: &Profile, side: Side) -> f64 {
    let [upper, lower, foot, _] = leg_slots(side);
    let hip = at(g, p, upper);
    let knee = at(g, p, lower);
    let ankle = at(g, p, foot);
    let mut a = knee;
    a.sub(&hip).normalize();
    let mut b = ankle;
    b.sub(&knee).normalize();
    acos(clamp(a.dot(&b), -1.0, 1.0))
}

fn apply(s: &mut Setup, rise: f64) -> bool {
    s.solver.apply(&s.p, &mut s.g, rise, 0.0, None)
}

#[test]
fn opts_out_when_legs_are_absent_partial_seated_degenerate_or_custom_anatomy() {
    let (mut g, mut p) = avatar();
    for side in Side::BOTH {
        for slot in leg_slots(side) {
            p.bones[slot as usize] = NO_NODE;
        }
    }
    assert!(create(&mut g, &p).is_none(), "no legs");

    let (mut g, mut p) = avatar();
    p.bones[BoneSlot::FootR as usize] = NO_NODE;
    assert!(create(&mut g, &p).is_none(), "partial");

    let (mut g, p) = avatar();
    for side in Side::BOTH {
        let [_, lower, foot, _] = leg_slots(side);
        // Knee forward, shin down: a seated leg keeps a downward ankle but its
        // hip-to-ankle span is too short for the standing classifier.
        g.set_local_position(bone(&p, lower), &Vec3::new(0.0, 0.0, 0.25));
        g.set_local_position(bone(&p, foot), &Vec3::new(0.0, -0.24, 0.0));
    }
    update(&mut g);
    assert!(create(&mut g, &p).is_none(), "seated");

    let (mut g, p) = avatar();
    g.set_local_position(bone(&p, BoneSlot::LowerLegL), &Vec3::default());
    update(&mut g);
    assert!(create(&mut g, &p).is_none(), "degenerate");

    let (mut g, mut p) = avatar();
    p.anatomy = Some(JointTable::human());
    assert!(create(&mut g, &p).is_none(), "custom anatomy");

    let (mut g, p) = avatar();
    assert!(g.local_quaternion(ROOT).equals(&Quat::default()));
    g.set_local_quaternion(ROOT, &euler(0.0, 0.0, PI / 2.0));
    update(&mut g);
    assert!(create(&mut g, &p).is_none(), "lying");

    let (mut g, p) = avatar();
    g.set_local_scale(bone(&p, BoneSlot::LowerLegL), &Vec3::new(1.0, 1.1, 1.0));
    update(&mut g);
    assert!(create(&mut g, &p).is_none(), "anisotropic");

    let (mut g, p) = avatar();
    let ulp = 1.0 - 0.5f64.powi(24);
    g.set_local_scale(bone(&p, BoneSlot::LowerLegL), &Vec3::new(1.0, ulp, ulp));
    update(&mut g);
    let mut solver = create(&mut g, &p).expect("float round-off is still uniform");
    let anchor = at(&mut g, &p, BoneSlot::FootL);
    solver.apply(&p, &mut g, 0.0, 0.0, None);
    assert!(at(&mut g, &p, BoneSlot::FootL).distance_to(&anchor) < 1e-7);

    let (mut g, mut p) = avatar();
    p.bones[BoneSlot::ToeL as usize] = NO_NODE;
    p.bones[BoneSlot::ToeR as usize] = NO_NODE;
    assert!(create(&mut g, &p).is_some(), "no toe");
}

#[test]
fn opts_out_when_a_resolved_core_chain_is_not_a_direct_supported_topology() {
    // The TS interposes a twist bone between the thigh and the shin; a graph cannot gain a
    // node, so the shin slot names a bone whose parent is not the thigh instead.
    let (mut g, mut p) = avatar();
    p.bones[BoneSlot::LowerLegL as usize] = bone(&p, BoneSlot::FootL);
    assert!(create(&mut g, &p).is_none());
}

#[test]
fn keeps_a_quiet_standing_pose_planted_without_accumulating_drift() {
    let mut s = setup();
    let anchors = FEET.map(|f| at(&mut s.g, &s.p, f));
    let knees = [BoneSlot::LowerLegL, BoneSlot::LowerLegR].map(|k| at(&mut s.g, &s.p, k));
    let transforms = CORE.map(|slot| {
        let b = bone(&s.p, slot);
        (s.g.local_position(b), s.g.local_scale(b))
    });
    let toes = [BoneSlot::ToeL, BoneSlot::ToeR].map(|t| s.g.local_quaternion(bone(&s.p, t)));

    apply(&mut s, 0.0);
    apply(&mut s, 0.0);
    update(&mut s.g);

    for i in 0..2 {
        assert!(at(&mut s.g, &s.p, FEET[i]).distance_to(&anchors[i]) < CLOSE);
        let knee = [BoneSlot::LowerLegL, BoneSlot::LowerLegR][i];
        assert!(at(&mut s.g, &s.p, knee).distance_to(&knees[i]) < CLOSE);
    }
    for (slot, (p0, s0)) in CORE.iter().zip(transforms) {
        let b = bone(&s.p, *slot);
        assert_eq!(s.g.local_position(b).distance_to(&p0), 0.0);
        assert_eq!(s.g.local_scale(b).distance_to(&s0), 0.0);
    }
    for (t, q) in [BoneSlot::ToeL, BoneSlot::ToeR].iter().zip(toes) {
        assert_eq!(s.g.local_quaternion(bone(&s.p, *t)).angle_to(&q), 0.0);
    }
}

fn straighten(g: &mut Graph, p: &Profile) {
    for side in Side::BOTH {
        let [_, lower, foot, _] = leg_slots(side);
        g.set_local_position(bone(p, lower), &Vec3::new(0.0, -0.25, 0.0));
        g.set_local_position(bone(p, foot), &Vec3::new(0.0, -0.24, 0.0));
    }
    update(g);
}

/// `profile.body.forward` through the chest's world rotation.
fn body_forward(g: &mut Graph, p: &Profile, forward: Vec3) -> Vec3 {
    let chest = bone(p, BoneSlot::Chest);
    let mut f = forward;
    f.apply_quaternion(&g.world_quaternion(chest)).normalize();
    f
}

#[test]
fn uses_a_stable_anatomical_pole_for_an_exactly_straight_rest_leg() {
    let (mut g, p) = avatar();
    straighten(&mut g, &p);
    let mut solver = create(&mut g, &p).expect("straight standing legs were not accepted");

    g.position[0..3].copy_from_slice(&[0.17, -0.11, 0.29]);
    g.set_local_quaternion(ROOT, &euler(0.0, 0.37, 0.0));
    update(&mut g);
    let anchors = FEET.map(|f| at(&mut g, &p, f));
    nudge(&mut g, bone(&p, BoneSlot::Hips), 0.025, -0.04, 0.012);
    update(&mut g);
    solver.apply(&p, &mut g, 0.0, 0.0, None);

    let forward = body_forward(&mut g, &p, p.body.unwrap().forward);
    for side in Side::BOTH {
        let [upper, lower, foot, _] = leg_slots(side);
        let hip = at(&mut g, &p, upper);
        let mut knee = at(&mut g, &p, lower);
        let ankle = at(&mut g, &p, foot);
        assert!(knee.sub(&hip).dot(&forward) > 1e-4);
        assert!(ankle.distance_to(&anchors[side as usize]) < CLOSE);
    }

    let knees = [BoneSlot::LowerLegL, BoneSlot::LowerLegR].map(|k| at(&mut g, &p, k));
    solver.apply(&p, &mut g, 0.0, 0.0, None);
    for (k, knee) in [BoneSlot::LowerLegL, BoneSlot::LowerLegR].iter().zip(knees) {
        assert!(at(&mut g, &p, *k).distance_to(&knee) < CLOSE);
    }
}

#[test]
fn bends_a_straight_rest_leg_forward_from_the_hips_when_the_profile_has_no_body_frame() {
    let (mut g, mut p) = avatar();
    straighten(&mut g, &p);
    // Turned to face root +Z, so no fixed root axis can stand in for forward.
    let hips = bone(&p, BoneSlot::Hips);
    assert!(g.local_quaternion(hips).equals(&Quat::default()));
    g.set_local_quaternion(hips, &euler(0.0, PI, 0.0));
    update(&mut g);
    let forward = body_forward(&mut g, &p, p.body.unwrap().forward);
    assert!(forward.z > 0.99);
    p.body = None;
    let mut solver = create(&mut g, &p).expect("straight standing legs were not accepted");

    nudge(&mut g, hips, 0.0, -0.04, 0.0);
    update(&mut g);
    solver.apply(&p, &mut g, 0.0, 0.0, None);
    for side in Side::BOTH {
        let [upper, lower, _, _] = leg_slots(side);
        let hip = at(&mut g, &p, upper);
        let mut knee = at(&mut g, &p, lower);
        assert!(knee.sub(&hip).dot(&forward) > 1e-4);
    }
}

#[test]
fn keeps_both_ankles_planted_while_a_breath_and_weight_shift_bend_the_knees() {
    let mut s = setup();
    let anchors = FEET.map(|f| at(&mut s.g, &s.p, f));
    let rest_angles = Side::BOTH.map(|side| knee_angle(&mut s.g, &s.p, side));
    let hips = bone(&s.p, BoneSlot::Hips);
    nudge(&mut s.g, hips, 0.025, -0.045, 0.015);
    assert!(s.g.local_quaternion(hips).equals(&Quat::default()));
    s.g.set_local_quaternion(hips, &euler(0.0, 0.0, 0.08));
    update(&mut s.g);

    apply(&mut s, 0.0);
    for side in Side::BOTH {
        let i = side as usize;
        assert!(at(&mut s.g, &s.p, FEET[i]).distance_to(&anchors[i]) < CLOSE);
        assert!(knee_angle(&mut s.g, &s.p, side) > rest_angles[i] + 0.1);
    }
}

#[test]
fn lifts_both_ankle_targets_by_the_current_positive_rise() {
    let mut s = setup();
    let anchors = FEET.map(|f| at(&mut s.g, &s.p, f));
    let lift = 0.05;
    nudge(&mut s.g, bone(&s.p, BoneSlot::Hips), 0.0, lift, 0.0);
    update(&mut s.g);

    apply(&mut s, lift);
    for i in 0..2 {
        let mut expected = anchors[i];
        expected.add(&Vec3::new(0.0, lift, 0.0));
        assert!(at(&mut s.g, &s.p, FEET[i]).distance_to(&expected) < CLOSE);
    }
}

#[test]
fn follows_root_translation_rotation_and_non_uniform_scale_in_metric_space() {
    let (mut g, p) = avatar();
    centimetre(&mut g);
    let mut solver = create(&mut g, &p).expect("centimetre legs were not accepted");
    let mut root_inverse = g.current_matrix_world(ROOT);
    root_inverse.invert();
    let anchors = FEET.map(|f| {
        let mut v = at(&mut g, &p, f);
        v.apply_matrix4(&root_inverse);
        v
    });
    let orientation = FEET.map(|f| root_relative_q(&g, bone(&p, f)));
    let transforms = CORE.map(|slot| {
        let b = bone(&p, slot);
        (g.local_position(b), g.local_scale(b))
    });

    g.position[0..3].copy_from_slice(&[0.4, -0.2, 0.7]);
    g.set_local_quaternion(ROOT, &euler(0.2, -0.3, 0.15));
    g.scale[0..3].copy_from_slice(&[0.013, 0.008, 0.011]);
    update(&mut g);
    solver.apply(&p, &mut g, 0.0, 0.0, None);

    let root_world = g.current_matrix_world(ROOT);
    for i in 0..2 {
        let mut expected = anchors[i];
        expected.apply_matrix4(&root_world);
        assert!(at(&mut g, &p, FEET[i]).distance_to(&expected) < CLOSE);
        let q = root_relative_q(&g, bone(&p, FEET[i]));
        assert!(q.angle_to(&orientation[i]) < CLOSE);
    }
    for (slot, (p0, s0)) in CORE.iter().zip(transforms) {
        let b = bone(&p, *slot);
        assert_eq!(g.local_position(b).distance_to(&p0), 0.0);
        assert_eq!(g.local_scale(b).distance_to(&s0), 0.0);
    }
}

#[test]
fn preserves_foot_orientation_through_a_nested_non_uniform_metric_frame() {
    let (mut g, p, metric) = with_frame_above_hips();
    g.set_local_scale(metric, &Vec3::new(1.2, 0.8, 1.1));
    g.set_local_quaternion(metric, &euler(0.08, -0.14, 0.05));
    for f in FEET {
        let b = bone(&p, f);
        assert!(g.local_quaternion(b).equals(&Quat::default()));
        g.set_local_quaternion(b, &euler(0.13, -0.19, 0.11));
    }
    update(&mut g);
    let mut solver = create(&mut g, &p).expect("nested standing legs were not accepted");
    assert_eq!(solver.metric, metric);

    let mut metric_inverse = g.current_matrix_world(metric);
    metric_inverse.invert();
    let mut root_inverse = g.current_matrix_world(ROOT);
    root_inverse.invert();
    let root_anchors = FEET.map(|f| {
        let mut v = at(&mut g, &p, f);
        v.apply_matrix4(&root_inverse);
        v
    });
    let rest_matrices = FEET.map(|f| {
        let mut m = root_inverse;
        m.multiply(&g.current_matrix_world(bone(&p, f)));
        m
    });

    nudge(&mut g, bone(&p, BoneSlot::Hips), 0.0, -0.02, 0.0);
    update(&mut g);
    solver.apply(&p, &mut g, 0.0, 0.0, None);

    let root_world = g.current_matrix_world(ROOT);
    for i in 0..2 {
        let foot = bone(&p, FEET[i]);
        let mut expected_anchor = root_anchors[i];
        expected_anchor.apply_matrix4(&root_world);
        assert!(at(&mut g, &p, FEET[i]).distance_to(&expected_anchor) < CLOSE);

        let mut expected = metric_inverse;
        expected.multiply(&root_world).multiply(&rest_matrices[i]);
        let mut expected_q = Quat::default();
        expected.decompose(&mut Vec3::default(), &mut expected_q, &mut Vec3::default());
        let mut actual = metric_inverse;
        actual.multiply(&g.current_matrix_world(foot));
        let mut actual_q = Quat::default();
        actual.decompose(&mut Vec3::default(), &mut actual_q, &mut Vec3::default());
        assert!(actual_q.angle_to(&expected_q) < CLOSE);
    }
}

#[test]
fn leaves_the_author_pose_intact_when_the_two_legs_have_no_common_downward_reach() {
    let mut s = setup();
    let hips = bone(&s.p, BoneSlot::Hips);
    let n = 3 * hips as usize;
    s.g.position[n] = 0.5;
    update(&mut s.g);
    let hip_position = s.g.local_position(hips);
    let rotations = CORE.map(|slot| s.g.local_quaternion(bone(&s.p, slot)));

    apply(&mut s, 0.0);
    assert_eq!(s.g.local_position(hips).distance_to(&hip_position), 0.0);
    for (slot, q) in CORE.iter().zip(rotations) {
        assert_eq!(s.g.local_quaternion(bone(&s.p, *slot)).angle_to(&q), 0.0);
    }
}

#[test]
fn leaves_every_bone_as_posed_when_a_foot_target_fails_after_both_reaches_solve() {
    let mut s = setup();
    // Lower the root so the hips must drop and the left leg must re-aim.
    s.g.position[1] -= 0.03;
    update(&mut s.g);
    let posed = SLOTS.map(|slot| s.g.local_quaternion(bone(&s.p, slot)));
    let hips_at = s.g.local_position(bone(&s.p, BoneSlot::Hips));
    s.solver.legs[1].foot_rest_root_matrix = Mat4::from_elements([f64::NAN; 16]);

    assert!(!apply(&mut s, 0.0));

    assert!(
        s.g.local_position(bone(&s.p, BoneSlot::Hips))
            .equals(&hips_at)
    );
    for (slot, q) in SLOTS.iter().zip(posed) {
        assert!(
            s.g.local_quaternion(bone(&s.p, *slot)).equals(&q),
            "{slot:?}"
        );
    }
}

#[test]
fn each_side_keeps_its_own_bent_rest_pole() {
    // Splay the left knee so the two sides' rest poles differ; neither may take the other's.
    let (mut g, p) = avatar();
    nudge(&mut g, bone(&p, BoneSlot::LowerLegL), 0.03, 0.0, 0.0);
    update(&mut g);
    let legs = create(&mut g, &p).expect("splayed standing legs were not accepted");
    let (mut g0, p0) = avatar();
    let symmetric = create(&mut g0, &p0).unwrap();
    let (left, right) = (legs.legs[0].knee_pole, legs.legs[1].knee_pole);
    assert_ne!(left, right);
    assert_ne!(left, symmetric.legs[0].knee_pole);
    assert_eq!(right, symmetric.legs[1].knee_pole);
    assert!((left.length() - 1.0).abs() < 1e-12);
    assert!((right.length() - 1.0).abs() < 1e-12);
}

// --- legs-soft.test.ts -------------------------------------------------------------

const ROUND_OFF: f64 = 1e-10;

struct Soft {
    g: Graph,
    p: Profile,
    solver: GroundedLegs,
    hips: u32,
    rest: Vec3,
    anchors: [Vec3; 2],
    upper: f64,
    lower: f64,
    span: f64,
    scale: f64,
}

fn soft(scale: f64, straight: bool) -> Soft {
    let (mut g, p) = avatar();
    if straight {
        for side in Side::BOTH {
            let [_, lower, foot, _] = leg_slots(side);
            for b in [bone(&p, lower), bone(&p, foot)] {
                g.position[3 * b as usize + 2] = 0.0;
            }
        }
        update(&mut g);
    }
    if scale != 1.0 {
        centimetre(&mut g);
    }
    let solver = create(&mut g, &p).expect("synthetic standing legs were not accepted");
    let hips = bone(&p, BoneSlot::Hips);
    let rest = g.local_position(hips);
    let anchors = FEET.map(|f| at(&mut g, &p, f));
    let hip = at(&mut g, &p, BoneSlot::UpperLegL);
    let knee = at(&mut g, &p, BoneSlot::LowerLegL);
    Soft {
        upper: hip.distance_to(&knee),
        lower: knee.distance_to(&anchors[0]),
        span: hip.distance_to(&anchors[0]),
        g,
        p,
        solver,
        hips,
        rest,
        anchors,
        scale,
    }
}

impl Soft {
    fn apply(&mut self) -> bool {
        self.solver.apply(&self.p, &mut self.g, 0.0, 0.0, None)
    }

    fn angle(&mut self, side: Side) -> f64 {
        let [upper, lower, foot, _] = leg_slots(side);
        let hip = at(&mut self.g, &self.p, upper);
        let knee = at(&mut self.g, &self.p, lower);
        let mut ankle = at(&mut self.g, &self.p, foot);
        let mut a = knee;
        a.sub(&hip);
        a.angle_to(ankle.sub(&knee))
    }

    fn snapshot(&mut self) -> Vec<f64> {
        let mut out = Vec::new();
        for slot in SLOTS {
            let b = bone(&self.p, slot);
            let w = self.g.world_position(b);
            let q = self.g.local_quaternion(b);
            out.extend([w.x, w.y, w.z, q.x, q.y, q.z, q.w]);
        }
        out
    }

    fn expect_anchors(&mut self) {
        for (f, anchor) in FEET.iter().zip(self.anchors) {
            let foot = at(&mut self.g, &self.p, *f);
            assert!(foot.distance_to(&anchor) < ROUND_OFF);
        }
    }
}

fn hard_bend(upper: f64, lower: f64, distance: f64) -> f64 {
    let reach = js_min(distance, upper + lower);
    PI - acos(clamp(
        (upper * upper + lower * lower - reach * reach) / (2.0 * upper * lower),
        -1.0,
        1.0,
    ))
}

fn expect_same(actual: &[f64], expected: &[f64]) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected) {
        assert!((a - e).abs() < ROUND_OFF, "{a} against {e}");
    }
}

#[test]
fn soft_keeps_the_captured_quiet_rest_fixed_on_first_and_repeated_solves() {
    for scale in [1.0, 0.01] {
        let mut h = soft(scale, false);
        let before = h.snapshot();
        for _ in 0..6 {
            assert!(h.apply());
            expect_same(&h.snapshot(), &before);
            assert!(h.g.local_position(h.hips).equals(&h.rest));
        }
    }
}

#[test]
fn soft_bounds_knee_rate_by_the_rest_derivative_while_retaining_both_anchors() {
    for scale in [1.0, 0.01] {
        let mut h = soft(scale, false);
        let maximum = h.upper + h.lower;
        let zone = js_min(0.01 * maximum, maximum - h.span);
        let start = maximum - zone;
        // At the join the soft derivative equals the ordinary two-link derivative.
        // Its soft-branch value decreases as reach approaches full extension.
        let gap = h.upper - h.lower;
        let bound =
            (2.0 * start) / sqrt((maximum * maximum - start * start) * (start * start - gap * gap));
        let step = zone / 20.0;
        let (mut previous, mut previous_hard): (Option<f64>, Option<f64>) = (None, None);
        let (mut peak, mut hard_peak, mut correction) = (0.0, 0.0, 0.0);
        for sample in -20..=80 {
            let offset = f64::from(sample) * step;
            let mut hp = h.rest;
            hp.y += offset / h.scale;
            h.g.set_local_position(h.hips, &hp);
            update(&mut h.g);
            let raw_span = at(&mut h.g, &h.p, BoneSlot::UpperLegL).distance_to(&h.anchors[0]);
            let raw_y = h.g.local_position(h.hips).y;
            assert!(h.apply());
            correction = js_max(correction, (raw_y - h.g.local_position(h.hips).y) * h.scale);
            h.expect_anchors();
            let current = h.angle(Side::L);
            let hard = hard_bend(h.upper, h.lower, raw_span);
            if let (Some(p), Some(ph)) = (previous, previous_hard) {
                peak = js_max(peak, (current - p).abs() / step);
                hard_peak = js_max(hard_peak, (hard - ph).abs() / step);
            }
            previous = Some(current);
            previous_hard = Some(hard);
        }
        assert!(correction > zone, "{scale}");
        assert!(peak <= bound + 1e-6, "{scale}");
        assert!(hard_peak > bound * 3.0, "{scale}");
    }
}

#[test]
fn soft_applies_a_nonzero_correction_before_hard_reach_and_follows_root_placement() {
    let mut h = soft(0.01, false);
    let mut root_inverse = h.g.current_matrix_world(ROOT);
    root_inverse.invert();
    let local = h.anchors.map(|a| {
        let mut v = a;
        v.apply_matrix4(&root_inverse);
        v
    });
    h.g.position[0..3].copy_from_slice(&[0.4, -0.2, 0.7]);
    h.g.set_local_quaternion(ROOT, &euler(0.0, 0.37, 0.0));
    update(&mut h.g);
    let root_world = h.g.current_matrix_world(ROOT);
    h.anchors = local.map(|a| {
        let mut v = a;
        v.apply_matrix4(&root_world);
        v
    });
    let gap = h.upper + h.lower - h.span;
    let hips = h.hips;
    nudge(&mut h.g, hips, 0.0, (gap * 0.5) / h.scale, 0.0);
    let raw = h.g.local_position(hips);
    update(&mut h.g);
    let span = at(&mut h.g, &h.p, BoneSlot::UpperLegL).distance_to(&h.anchors[0]);
    assert!(span < h.upper + h.lower);
    assert!(h.apply());
    assert!((raw.y - h.g.local_position(hips).y) * h.scale > gap * 0.05);
    h.expect_anchors();
}

#[test]
fn soft_keeps_ordinary_bent_poses_bit_identical_to_the_unsoftened_solve() {
    let solve = |unsoftened: bool| {
        let mut h = soft(1.0, false);
        if unsoftened {
            for state in &mut h.solver.legs {
                state.soft_zone = 0.0;
            }
        }
        let hips = h.hips;
        nudge(&mut h.g, hips, 0.012, -0.035, 0.006);
        update(&mut h.g);
        let raw = h.g.local_position(hips);
        assert!(h.apply());
        assert!(h.g.local_position(hips).equals(&raw));
        h.expect_anchors();
        for side in Side::BOTH {
            let [upper, _, foot, _] = leg_slots(side);
            let distance = at(&mut h.g, &h.p, upper).distance_to(&at(&mut h.g, &h.p, foot));
            let want = hard_bend(h.upper, h.lower, distance);
            assert!((h.angle(side) - want).abs() < ROUND_OFF);
        }
        h.snapshot()
    };
    let softened = solve(false);
    let bits = |v: Vec<f64>| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(solve(true)), bits(softened));
}

#[test]
fn soft_keeps_exactly_straight_rest_finite_and_fixed_with_a_hard_fallback() {
    let mut h = soft(1.0, true);
    let before = h.snapshot();
    assert!(h.apply());
    expect_same(&h.snapshot(), &before);
    let hips = h.hips;
    h.g.position[3 * hips as usize + 1] += 0.01;
    assert!(h.apply());
    assert!(h.snapshot().iter().all(|v| v.is_finite()));
    h.expect_anchors();
    assert!(h.g.local_position(hips).distance_to(&h.rest) < ROUND_OFF);
}

// --- legs-turn.test.ts -------------------------------------------------------------

const TURNS: [f64; 3] = [PI / 2.0, PI, -PI / 2.0];
const UP: Vec3 = Vec3::new(0.0, 1.0, 0.0);

fn turn_world(g: &mut Graph, p: &Profile, slot: BoneSlot) -> Vec3 {
    update(g);
    at(g, p, slot)
}

fn turn_world_q(g: &mut Graph, p: &Profile, slot: BoneSlot) -> Quat {
    update(g);
    g.world_quaternion(bone(p, slot))
}

fn turned(point: &Vec3, pivot: &Vec3, turn: f64) -> Vec3 {
    let mut offset = *point;
    offset.sub(pivot).apply_axis_angle(&UP, turn);
    offset.add(pivot);
    offset
}

fn knee_bend(g: &mut Graph, p: &Profile, side: Side) -> f64 {
    let [upper, lower, foot, _] = leg_slots(side);
    let hip = turn_world(g, p, upper);
    let knee = turn_world(g, p, lower);
    let mut ankle = turn_world(g, p, foot);
    let mut a = knee;
    a.sub(&hip);
    a.angle_to(ankle.sub(&knee))
}

/// A plain armature, a centimetre armature, and a rebased, turned parent, under a `Rig`.
fn turn_setup(parent: usize) -> (Graph, Profile, Rig) {
    let (mut g, p) = avatar();
    if parent == 1 {
        centimetre(&mut g);
    }
    if parent == 2 {
        let rest: Vec<Mat4> = (0..g.len() as u32)
            .map(|i| g.current_matrix_world(i))
            .collect();
        g.set_local_quaternion(ROOT, &euler(0.0, 0.0, PI / 2.0));
        update(&mut g);
        for i in 0..g.len() as u32 {
            let Some(parent) = g.parent_of(i) else {
                continue;
            };
            if g.flags[i as usize] & crate::scene::graph::flag::BONE == 0 {
                continue;
            }
            let mut m = g.current_matrix_world(parent);
            m.invert().multiply(&rest[i as usize]);
            let (mut position, mut q, mut s) = (Vec3::default(), Quat::default(), Vec3::default());
            m.decompose(&mut position, &mut q, &mut s);
            g.set_local_position(i, &position);
            g.set_local_quaternion(i, &q);
            g.set_local_scale(i, &s);
            g.update_matrix_world(i, true);
        }
        update(&mut g);
    }
    assert!(
        create(&mut g, &p).is_some(),
        "turned standing legs were not accepted"
    );
    let rig = Rig::new(p.clone(), &mut g);
    (g, p, rig)
}

#[test]
fn turn_lands_the_rest_pose_rotated_about_the_stance_centre() {
    for parent in 0..3 {
        for turn in TURNS {
            let (mut g, p, mut rig) = turn_setup(parent);
            let rest = SLOTS.map(|slot| turn_world(&mut g, &p, slot));
            let rest_q = SLOTS.map(|slot| turn_world_q(&mut g, &p, slot));
            let bend = Side::BOTH.map(|side| knee_bend(&mut g, &p, side));
            let mut pivot = turn_world(&mut g, &p, BoneSlot::FootL);
            pivot
                .add(&turn_world(&mut g, &p, BoneSlot::FootR))
                .multiply_scalar(0.5);

            rig.plant_legs(&mut g, 0.0, turn, false);

            let mut yaw = Quat::default();
            yaw.set_from_axis_angle(&UP, turn);
            for (i, slot) in SLOTS.iter().enumerate() {
                let expected = turned(&rest[i], &pivot, turn);
                let got = turn_world(&mut g, &p, *slot);
                assert!(
                    got.distance_to(&expected) < 1e-9,
                    "{parent} {turn} {slot:?}"
                );
                let mut expected_q = yaw;
                expected_q.multiply(&rest_q[i]);
                assert!(turn_world_q(&mut g, &p, *slot).angle_to(&expected_q) < 1e-7);
            }
            for side in Side::BOTH {
                close(knee_bend(&mut g, &p, side), bend[side as usize], 9);
            }
        }
    }
}

#[test]
fn turn_keeps_the_feet_where_a_plain_plant_puts_them_when_the_turn_is_zero() {
    for parent in 0..3 {
        let (mut a, p, mut ra) = turn_setup(parent);
        let (mut b, _, mut rb) = turn_setup(parent);
        // The TS calls `plantLegs(0.03)` against `plantLegs(0.03, 0)`: one default, one stated.
        ra.plant_legs(&mut a, 0.03, 0.0, false);
        rb.plant_legs(&mut b, 0.03, 0.0, false);
        let dump = |g: &mut Graph| {
            let mut out = Vec::new();
            for slot in SLOTS {
                let w = turn_world(g, &p, slot);
                let (q, x) = (
                    g.local_quaternion(bone(&p, slot)),
                    g.local_position(bone(&p, slot)),
                );
                out.extend([w.x, w.y, w.z, q.x, q.y, q.z, q.w, x.x, x.y, x.z].map(f64::to_bits));
            }
            out
        };
        assert_eq!(dump(&mut b), dump(&mut a));
    }
}

#[test]
fn turn_plants_the_same_feet_at_a_height_whatever_the_turn() {
    for parent in 0..3 {
        let (mut g, p, mut rig) = turn_setup(parent);
        let mut pivot = turn_world(&mut g, &p, BoneSlot::FootL);
        pivot
            .add(&turn_world(&mut g, &p, BoneSlot::FootR))
            .multiply_scalar(0.5);
        let rest = FEET.map(|f| turn_world(&mut g, &p, f));
        rig.plant_legs(&mut g, 0.04, PI / 2.0, false);
        for i in 0..2 {
            let mut expected = turned(&rest[i], &pivot, PI / 2.0);
            expected.add_scaled_vector(&UP, 0.04);
            assert!(turn_world(&mut g, &p, FEET[i]).distance_to(&expected) < 1e-9);
        }
    }
}

#[test]
fn stance_pivot_is_the_midpoint_of_the_rest_anchors_in_world_space() {
    let mut s = setup();
    let mut mid = at(&mut s.g, &s.p, BoneSlot::FootL);
    mid.add(&at(&mut s.g, &s.p, BoneSlot::FootR))
        .multiply_scalar(0.5);
    assert!(s.solver.stance_pivot(&mut s.g).distance_to(&mid) < 1e-12);
}
// --- legs-turn.test.ts, the cases that use the rig's body context ------------------------

#[test]
fn turn_is_rebuilt_from_the_snapshot_never_stacked_on_itself() {
    let (mut g, p) = avatar();
    let mut rig = Rig::new(p.clone(), &mut g);
    let turn = PI / 2.0;
    rig.capture_proposed_body_context(&mut g, 0.0, turn);
    rig.apply_body_context(&mut g, 1.0, 1.0, false);
    let once = turn_world_q(&mut g, &p, BoneSlot::Hips);
    // The commit captures again once the pelvis is already turned.
    rig.capture_proposed_body_context(&mut g, 0.0, turn);
    rig.apply_body_context(&mut g, 1.0, 1.0, false);
    assert!(turn_world_q(&mut g, &p, BoneSlot::Hips).angle_to(&once) < 1e-9);
}

#[test]
fn turn_without_standing_legs_yaws_the_hips_about_their_own_vertical() {
    for rebase in [false, true] {
        let (mut g, mut p) = avatar();
        for side in Side::BOTH {
            for slot in leg_slots(side) {
                p.bones[slot as usize] = NO_NODE;
            }
        }
        if rebase {
            g.set_local_quaternion(ROOT, &euler(0.0, 0.0, PI / 2.0));
        }
        update(&mut g);
        let mut rig = Rig::new(p.clone(), &mut g);
        let before = turn_world(&mut g, &p, BoneSlot::Hips);
        let before_q = turn_world_q(&mut g, &p, BoneSlot::Hips);
        rig.plant_legs(&mut g, 0.0, PI / 2.0, false);
        assert!(turn_world(&mut g, &p, BoneSlot::Hips).distance_to(&before) < 1e-9);
        let mut expected = *Quat::default().set_from_axis_angle(&UP, PI / 2.0);
        expected.multiply(&before_q);
        assert!(turn_world_q(&mut g, &p, BoneSlot::Hips).angle_to(&expected) < 1e-7);
    }
}

// --- legs-soft.test.ts, the case that uses the rig's body context ------------------------

#[test]
fn soft_reconstructs_uncorrected_rig_contexts_through_alpha_zero_and_retries_without_drift() {
    let mut h = soft(1.0, false);
    let mut rig = Rig::new(h.p.clone(), &mut h.g);
    let rest = h.snapshot();
    let gap = h.upper + h.lower - h.span;
    let hips = h.hips;
    nudge(&mut h.g, hips, 0.0, gap * 0.5, 0.0);
    let raw = h.g.local_position(hips);
    rig.plant_legs(&mut h.g, 0.0, 0.0, false);
    assert!(raw.y - h.g.local_position(hips).y > gap * 0.05);
    rig.capture_proposed_body_context(&mut h.g, 0.0, 0.0);
    rig.apply_body_context(&mut h.g, 1.0, 1.0, false);
    let expected = h.snapshot();
    for _ in 0..6 {
        rig.capture_proposed_body_context(&mut h.g, 0.0, 0.0);
        rig.apply_body_context(&mut h.g, 0.0, 0.0, false);
        expect_same(&h.snapshot(), &rest);
        rig.apply_body_context(&mut h.g, 0.5, 0.5, false);
        rig.apply_body_context(&mut h.g, 1.0, 1.0, false);
        expect_same(&h.snapshot(), &expected);
        h.expect_anchors();
    }
}
