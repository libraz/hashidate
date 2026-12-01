//! `tests/rig/elbow-swivel.test.ts`, on the base avatar.
//!
//! Each gesture slot carries its own elbow, and tracking runs on elapsed time,
//! so neither a second slot solving the same arm nor a faster display changes
//! where one slot's elbow is after a given time.
use super::*;
use crate::anatomy::cost::ArmStrain;
use crate::math::f::{js_round, sqrt};
use crate::rig::reach::FRAME_REFRESHES;
use crate::rig::testkit::{Arms, close};

struct Setup {
    arms: Arms,
    shoulder: Vec3,
    ahead: Vec3,
    across: Vec3,
}

fn setup() -> Setup {
    let mut arms = Arms::new();
    let shoulder = arms.shoulder(Side::R);
    let limb = arms.profile.limb[Side::R as usize];
    let span = limb.upper.unwrap_or(0.0) + limb.lower.unwrap_or(0.0);
    // In front of the chest and up, where the elbow circle is wide.
    let at = |x: f64, y: f64, z: f64| {
        let mut v = Vec3::new(x, y, z);
        v.multiply_scalar(span).add(&shoulder);
        v
    };
    let (ahead, across) = (at(-0.2, 0.25, 0.6), at(-0.6, -0.1, 0.4));
    Setup {
        arms,
        shoulder,
        ahead,
        across,
    }
}

fn pole_at_sine(arms: &mut Arms, shoulder: &Vec3, target: &Vec3, sine: f64) -> Vec3 {
    pole_at_sine_azimuth(arms, shoulder, target, sine, 0.0)
}

fn pole_at_sine_azimuth(
    arms: &mut Arms,
    shoulder: &Vec3,
    target: &Vec3,
    sine: f64,
    azimuth: f64,
) -> Vec3 {
    let limb = arms.profile.limb[Side::R as usize];
    let span = limb.upper.unwrap_or(0.0) + limb.lower.unwrap_or(0.0);
    let mut n = *target;
    n.sub(shoulder).normalize();
    let mut radial = Vec3::default();
    reach_ref(&mut arms.graph, &mut arms.anat, &n, &mut radial, None);
    if azimuth != 0.0 {
        radial.apply_axis_angle(&n, azimuth);
    }
    let mut offset = n;
    offset
        .multiply_scalar(sqrt(1.0 - sine * sine))
        .add_scaled_vector(&radial, sine)
        .multiply_scalar(span);
    let mut pole = *shoulder;
    pole.add(&offset);
    pole
}

fn pole_reliability(arms: &mut Arms, shoulder: &Vec3, target: &Vec3, pole: &Vec3) -> f64 {
    let mut n = *target;
    n.sub(shoulder).normalize();
    let mut offset = *pole;
    offset.sub(shoulder);
    swivel_with_reliability(&mut arms.graph, &mut arms.anat, &n, &offset, None)
        .unwrap()
        .1
}

fn fresh_reliability_at_sine(sine: f64) -> f64 {
    let Setup {
        mut arms,
        shoulder,
        ahead,
        ..
    } = setup();
    let pole = pole_at_sine(&mut arms, &shoulder, &ahead, sine);
    pole_reliability(&mut arms, &shoulder, &ahead, &pole)
}

fn remembered_angle(arms: &mut Arms, shoulder: &Vec3, target: &Vec3, out: &ArmSolution) -> f64 {
    let mut n = *target;
    n.sub(shoulder).normalize();
    let line = Line { s: *shoulder, n };
    ElbowSearch::remembered(&mut arms.graph, &mut arms.anat, &line, out, true).unwrap()
}

fn tracked_pole_peak(reverse: bool) -> f64 {
    let Setup {
        mut arms,
        shoulder,
        ahead,
        ..
    } = setup();
    arms.dt = 1.0 / 60.0;
    let mut sines: Vec<f64> = (0..=250).map(|i| i as f64 * 0.001).collect();
    if reverse {
        sines.reverse();
    }

    let mut slot = ArmSolution::default();
    let first_sine = sines[0];
    let first_pole =
        (first_sine > 0.0).then(|| pole_at_sine(&mut arms, &shoulder, &ahead, first_sine));
    let mut previous_reliability = first_pole.as_ref().map_or(0.0, |pole| {
        pole_reliability(&mut arms, &shoulder, &ahead, pole)
    });
    arms.solve_reach_natural(Side::R, &ahead, None, &mut slot, first_pole.as_ref());

    let mut peak = 0.0_f64;
    for &sine in sines.iter().skip(1) {
        let pole = (sine > 0.0).then(|| pole_at_sine(&mut arms, &shoulder, &ahead, sine));
        let reliability = pole.as_ref().map_or(0.0, |pole| {
            pole_reliability(&mut arms, &shoulder, &ahead, pole)
        });
        let previous = slot;
        arms.solve_reach_natural(Side::R, &ahead, None, &mut slot, pole.as_ref());
        let delta = previous.swivel_dir.angle_to(&slot.swivel_dir);
        let bound = PI * (reliability - previous_reliability).abs() + SWIVEL_SETTLE + 1e-6;
        assert!(
            delta <= bound,
            "tracked swivel step at sine {sine}: {delta} rad exceeds {bound} rad"
        );
        peak = js_max(peak, delta);
        previous_reliability = reliability;
    }
    peak
}

fn fresh_at_sine(sine: Option<f64>) -> ArmSolution {
    let Setup {
        mut arms,
        shoulder,
        ahead,
        ..
    } = setup();
    let mut out = ArmSolution::default();
    if let Some(sine) = sine {
        let pole = pole_at_sine(&mut arms, &shoulder, &ahead, sine);
        arms.solve_reach_natural(Side::R, &ahead, None, &mut out, Some(&pole));
    } else {
        arms.solve_reach_natural(Side::R, &ahead, None, &mut out, None);
    }
    out
}

/// Run one slot for `seconds` at `hz` from an elbow offset from its answer; the angle still
/// to close.
fn track_for(hz: f64, seconds: f64, interleave: bool) -> f64 {
    let Setup {
        mut arms,
        shoulder,
        ahead,
        across,
    } = setup();
    let mut slot = ArmSolution::default();
    let mut other = ArmSolution::default();
    arms.solve_reach_natural(Side::R, &ahead, None, &mut slot, None);
    let answer = slot.swivel_dir;
    // Push the remembered elbow 0.8 rad round its circle, about the reach line
    // expressed in the body frame the memory is kept in.
    let mut n = ahead;
    n.sub(&shoulder).normalize();
    let axis = Vec3::new(
        n.dot(arms.anat.right()),
        n.dot(arms.anat.up()),
        n.dot(arms.anat.fwd()),
    );
    slot.swivel_dir.apply_axis_angle(&axis, 0.8);
    arms.dt = 1.0 / hz;
    for _ in 0..js_round(seconds * hz) as usize {
        if interleave {
            arms.solve_reach_natural(Side::R, &across, None, &mut other, None);
        }
        arms.solve_reach_natural(Side::R, &ahead, None, &mut slot, None);
    }
    slot.swivel_dir.angle_to(&answer)
}

#[test]
fn settles_a_fresh_slot_at_its_answer_outright() {
    let Setup {
        mut arms, ahead, ..
    } = setup();
    let (mut a, mut b) = (ArmSolution::default(), ArmSolution::default());
    arms.solve_reach_natural(Side::R, &ahead, None, &mut a, None);
    arms.solve_reach_natural(Side::R, &ahead, None, &mut b, None);
    close(a.swivel_dir.length(), 1.0, 12);
    assert!(b.swivel_dir.angle_to(&a.swivel_dir) < 1e-12);
    assert!(b.links.upper_arm.angle_to(&a.links.upper_arm) < 1e-12);
}

#[test]
fn covers_the_same_ground_in_the_same_time_at_any_frame_rate() {
    let at60 = track_for(60.0, 1.0 / 12.0, false);
    let at144 = track_for(144.0, 1.0 / 12.0, false);
    assert!(at60 > 0.05);
    assert!(at60 < 0.8);
    close(at144, at60, 6);
}

#[test]
fn is_not_pulled_by_another_slot_solving_the_same_arm() {
    close(track_for(60.0, 0.1, true), track_for(60.0, 0.1, false), 12);
}

#[test]
fn keeps_the_elbow_where_it_was_when_the_reach_reference_switches_between_frames() {
    // The zero of the swivel angle is forward projected off the reach line,
    // and up once the reach runs close enough to forward. Two targets a degree
    // apart sit either side of that switch; what the slot remembers between
    // them must mean the same elbow in both frames.
    let Setup {
        mut arms, shoulder, ..
    } = setup();
    let limb = arms.profile.limb[Side::R as usize];
    let span = limb.upper.unwrap_or(0.0) + limb.lower.unwrap_or(0.0);
    let (fwd, up, right) = (*arms.anat.fwd(), *arms.anat.up(), *arms.anat.right());
    let bearing = |ahead: f64| {
        let rest = sqrt(1.0 - ahead * ahead);
        let mut v = Vec3::default();
        v.add_scaled_vector(&fwd, ahead)
            .add_scaled_vector(&up, -0.4 * rest)
            .add_scaled_vector(&right, -sqrt(1.0 - 0.16) * rest);
        v
    };
    let target = |ahead: f64| {
        let mut v = shoulder;
        v.add_scaled_vector(&bearing(ahead), 0.7 * span);
        v
    };
    let (before, after) = (target(0.86), target(0.88));
    let mut ref_before = Vec3::default();
    let mut ref_after = Vec3::default();
    reach_ref(
        &mut arms.graph,
        &mut arms.anat,
        &bearing(0.86),
        &mut ref_before,
        None,
    );
    reach_ref(
        &mut arms.graph,
        &mut arms.anat,
        &bearing(0.88),
        &mut ref_after,
        None,
    );
    assert!(ref_before.angle_to(&ref_after) > 1.0);

    let mut slot = ArmSolution::default();
    arms.dt = 1.0 / 60.0;
    for _ in 0..30 {
        arms.solve_reach_natural(Side::R, &before, None, &mut slot, None);
    }
    let held = slot.links.upper_arm;
    arms.solve_reach_natural(Side::R, &after, None, &mut slot, None);
    assert!(slot.links.upper_arm.angle_to(&held) < 0.05);
}

#[test]
fn refreshes_the_body_frame_once_per_search_not_once_per_candidate() {
    let Setup {
        mut arms, ahead, ..
    } = setup();
    let mut slot = ArmSolution::default();
    let before = FRAME_REFRESHES.with(|c| c.get());
    arms.solve_reach_natural(Side::R, &ahead, None, &mut slot, None);
    assert_eq!(FRAME_REFRESHES.with(|c| c.get()) - before, 1);
}

#[test]
fn tiny_pole_azimuth_motion_cannot_switch_the_solved_elbow() {
    let sine_a = 0.042_872_911_453;
    let sine_b = 0.042_872_912_407;
    let lower = fresh_at_sine(Some(sine_a));
    let upper = fresh_at_sine(Some(sine_b));
    let reliability_delta =
        (fresh_reliability_at_sine(sine_b) - fresh_reliability_at_sine(sine_a)).abs();
    let bound = PI * reliability_delta + 1e-6;
    let swivel_delta = lower.swivel_dir.angle_to(&upper.swivel_dir);
    assert!(
        swivel_delta <= bound,
        "swivel step {swivel_delta} rad exceeds {bound} rad"
    );
    assert!(
        lower.links.upper_arm.angle_to(&upper.links.upper_arm) < 0.01,
        "upper-arm discontinuity: {} rad",
        lower.links.upper_arm.angle_to(&upper.links.upper_arm)
    );
    assert!(
        lower.links.lower_arm.angle_to(&upper.links.lower_arm) < 0.01,
        "forearm discontinuity: {} rad",
        lower.links.lower_arm.angle_to(&upper.links.lower_arm)
    );
    assert!(
        lower.swivel_dir.angle_to(&upper.swivel_dir) < 0.01,
        "elbow direction discontinuity: {} rad",
        lower.swivel_dir.angle_to(&upper.swivel_dir)
    );
}

#[test]
fn fresh_fixed_radial_sweep_obeys_the_reliability_interpolation_bound() {
    let mut previous = fresh_at_sine(None);
    let mut previous_reliability = 0.0;
    for i in 1..=250 {
        let sine = i as f64 * 0.001;
        let current = fresh_at_sine(Some(sine));
        let reliability = fresh_reliability_at_sine(sine);
        let delta = previous.swivel_dir.angle_to(&current.swivel_dir);
        let bound = PI * (reliability - previous_reliability).abs() + 1e-6;
        assert!(
            delta <= bound,
            "fresh swivel step at sine {sine}: {delta} rad exceeds {bound} rad"
        );
        previous = current;
        previous_reliability = reliability;
    }
}

#[test]
fn reused_slot_tracks_a_dense_reliability_sweep_with_a_bounded_step() {
    let forward_peak = tracked_pole_peak(false);
    let reverse_peak = tracked_pole_peak(true);
    assert!(
        forward_peak < 0.03,
        "forward sweep jump: {forward_peak} rad"
    );
    assert!(
        reverse_peak < 0.03,
        "reverse sweep jump: {reverse_peak} rad"
    );
}

#[test]
fn tracked_arc_stays_continuous_when_authored_azimuth_crosses_the_antipode() {
    let Setup {
        mut arms,
        shoulder,
        ahead,
        ..
    } = setup();
    arms.dt = 100.0;
    let mut slot = ArmSolution::default();
    arms.solve_reach_natural(Side::R, &ahead, None, &mut slot, None);
    let natural = remembered_angle(&mut arms, &shoulder, &ahead, &slot);
    let epsilon = 0.01;
    let first_pole =
        pole_at_sine_azimuth(&mut arms, &shoulder, &ahead, 0.1, natural + PI - epsilon);
    let reliability = pole_reliability(&mut arms, &shoulder, &ahead, &first_pole);
    arms.solve_reach_natural(Side::R, &ahead, None, &mut slot, Some(&first_pole));
    let first = remembered_angle(&mut arms, &shoulder, &ahead, &slot);

    let second_pole =
        pole_at_sine_azimuth(&mut arms, &shoulder, &ahead, 0.1, natural - PI + epsilon);
    close(
        reliability,
        pole_reliability(&mut arms, &shoulder, &ahead, &second_pole),
        12,
    );
    arms.solve_reach_natural(Side::R, &ahead, None, &mut slot, Some(&second_pole));
    let second = remembered_angle(&mut arms, &shoulder, &ahead, &slot);
    assert!(
        swivel_delta(second - first).abs() < 0.05,
        "tracked answer crossed the antipode: {} rad",
        swivel_delta(second - first).abs()
    );
}

#[test]
fn interpolation_uses_the_previous_branch_across_the_antipode() {
    let epsilon = 0.01;
    let first = blended_swivel(0.0, PI - epsilon, 0.5, None);
    let fresh_after = blended_swivel(0.0, -PI + epsilon, 0.5, None);
    let tracked_after = blended_swivel(0.0, -PI + epsilon, 0.5, Some(first));
    assert!((fresh_after - first).abs() > 3.0);
    assert!(swivel_delta(tracked_after - first).abs() <= epsilon);
}

#[test]
fn exact_antipode_tie_uses_the_positive_shortest_arc_and_keeps_k0_on_ties() {
    assert_eq!(swivel_delta(-PI), PI);
    assert_eq!(blended_swivel(0.0, -PI, 0.5, None), PI * 0.5);
    assert_eq!(blended_swivel(0.0, -PI, 0.5, Some(0.0)), PI * 0.5);
}

#[test]
fn authored_and_natural_endpoint_answers_keep_their_existing_branches() {
    // A well-conditioned authored pole retains the exact authored branch;
    // a pole that gives no direction retains the natural branch.
    let authored_a = fresh_at_sine(Some(0.5));
    let authored_b = fresh_at_sine(Some(0.8));
    assert!(authored_a.swivel_dir.angle_to(&authored_b.swivel_dir) < 1e-12);
    assert!(
        authored_a
            .links
            .upper_arm
            .angle_to(&authored_b.links.upper_arm)
            < 1e-12
    );
    assert!(
        authored_a
            .links
            .lower_arm
            .angle_to(&authored_b.links.lower_arm)
            < 1e-12
    );
    let natural = fresh_at_sine(None);
    let degenerate = fresh_at_sine(Some(0.0));
    assert!(natural.swivel_dir.angle_to(&degenerate.swivel_dir) < 1e-12);
    assert!(
        natural
            .links
            .upper_arm
            .angle_to(&degenerate.links.upper_arm)
            < 1e-12
    );
    assert!(
        natural
            .links
            .lower_arm
            .angle_to(&degenerate.links.lower_arm)
            < 1e-12
    );
}

#[test]
fn fully_authored_pole_keeps_the_previous_strain_record() {
    let Setup {
        mut arms,
        shoulder,
        ahead,
        ..
    } = setup();
    let sentinel = ArmStrain {
        elevation: 0.11,
        rotation: 0.22,
        elbow: 0.33,
        forearm: 0.44,
        wrist_flex: 0.55,
        wrist_dev: 0.66,
        torso: 0.77,
    };
    arms.anat.strain = sentinel;
    let pole = pole_at_sine(&mut arms, &shoulder, &ahead, 0.5);
    let mut slot = ArmSolution::default();
    arms.solve_reach_natural(Side::R, &ahead, None, &mut slot, Some(&pole));
    assert_eq!(arms.anat.strain, sentinel);
}
