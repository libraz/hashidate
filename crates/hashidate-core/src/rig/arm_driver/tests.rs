use super::*;
use crate::anatomy::volumes::VolumePose;
use crate::corpus_replay::Corpus;
use crate::math::f::{EPSILON_2_3, hypot};
use crate::rig::arm_path::plan::ArmPathStatus;
use crate::rig::hands::EMPTY_SPEC;
use crate::rig::testkit::{
    Driven, Stream, avatar, centimetre, context_of, definition_values, euler, hash_halves,
};

const EXACT: f64 = 1e-8;
const SIDES: [Side; 2] = [Side::L, Side::R];

fn forward(c: &ArmConfiguration, d: &ArmDriver, context: &ArmForwardContext) -> ArmForwardResult {
    let mut out = ArmForwardResult::default();
    forward_arm(c, &d.calibration, context, &mut out);
    out
}

fn scaled(v: &Vec3, s: f64) -> Vec3 {
    let mut out = *v;
    out.multiply_scalar(s);
    out
}

// --- tests/rig/arm-driver.test.ts ----------------------------------------------------------

#[test]
fn reads_the_arm_channels_as_directions_whatever_their_length() {
    let mut h = Driven::new();
    assert!(h.anat.update(&mut h.graph));
    let context = h.context(Side::R);
    let (arm, _) = h.driver(Side::R);
    let pose = forward(
        &ArmConfiguration {
            elbow_flex: 0.9,
            wrist_flex: 0.3,
            ..arm.accepted_configuration
        },
        arm,
        &context,
    );
    let unit = *arm.compose_request(
        &context,
        &pose.u,
        &pose.l,
        &pose.h,
        Some(&pose.palm),
        1.0,
        0.0,
        &EMPTY_SPEC,
        &EMPTY_SPEC,
        false,
    );
    let scaled = *arm.compose_request(
        &context,
        &scaled(&pose.u, 1.7),
        &scaled(&pose.l, 0.6),
        &scaled(&pose.h, 2.3),
        Some(&pose.palm),
        1.0,
        0.0,
        &EMPTY_SPEC,
        &EMPTY_SPEC,
        false,
    );
    assert!(scaled.wrist.distance_to(&unit.wrist) < 1e-12);
    assert!(scaled.elbow.unwrap().distance_to(&unit.elbow.unwrap()) < 1e-12);
    assert!(scaled.hand.distance_to(&unit.hand) < 1e-12);
    let palm = unit.palm.expect("a palm");
    assert!(scaled.palm.unwrap().distance_to(&palm) < 1e-9);
}

// --- tests/rig/arm-palm-transport.test.ts, the `composeRequest` parts --------------------

/// The TS scenario: the left arm at unit scale, the right in centimetres, the root turned
/// for a negative deviation, and one FK pose with the given wrist.
fn transport(
    side: Side,
    flex: f64,
    deviation: f64,
) -> (
    Driven,
    ArmForwardContext,
    ArmConfiguration,
    ArmForwardResult,
) {
    let (mut g, p) = avatar();
    if side == Side::R {
        centimetre(&mut g);
    }
    let yaw = if deviation < 0.0 { 0.7 } else { 0.0 };
    g.set_local_quaternion(0, &euler(0.0, yaw, 0.0));
    g.update_matrix_world(0, true);
    let mut h = Driven::of(g, p);
    let context = h.context(side);
    let configuration = ArmConfiguration {
        shoulder_plane: 0.41,
        shoulder_lift: 0.72,
        humeral_rotation: 0.38,
        elbow_flex: 1.1,
        forearm_roll: 0.0,
        wrist_flex: flex,
        wrist_dev: deviation,
    };
    let f = forward(&configuration, h.driver(side).0, &context);
    (h, context, configuration, f)
}

#[test]
fn shares_the_mixed_wrist_fk_reference() {
    for (side, deviation) in [
        (Side::L, PI / 6.0),
        (Side::R, PI / 6.0),
        (Side::L, -PI / 6.0),
        (Side::R, -PI / 6.0),
    ] {
        let (mut h, context, _, f) = transport(side, PI / 3.0, deviation);
        let (driver, _) = h.driver(side);
        driver.set_request_roll_history(0.0);
        let mut compose = |target: Option<&Vec3>, weight: f64, twist: f64| {
            driver
                .compose_request(
                    &context,
                    &f.u,
                    &f.l,
                    &f.h,
                    target,
                    weight,
                    twist,
                    &EMPTY_SPEC,
                    &EMPTY_SPEC,
                    false,
                )
                .palm
                .expect("mixed wrist request lost its palm")
        };
        // A partial weight must not pull an already canonical palm toward a second convention.
        assert!(compose(Some(&f.palm), 0.5, 0.0).distance_to(&f.palm) < EXACT);
        let (twist, weight) = (0.4, 0.25);
        let mut target = f.palm;
        target.apply_axis_angle(&f.h, twist);
        let mut expected = f.palm;
        expected.apply_axis_angle(&f.h, twist * weight);
        assert!(compose(Some(&target), weight, 0.0).distance_to(&expected) < EXACT);
        // Pose twist is defined about the hand axis; it is not anatomical forearmRoll.
        assert!(compose(None, 0.0, twist).distance_to(&target) < EXACT);
        assert_eq!(driver.request_roll_history(), 0.0);
    }
}

#[test]
fn keeps_the_canonical_endpoint_and_validates_it() {
    for side in SIDES {
        let (mut h, context, configuration, f) = transport(side, PI / 3.0, -PI / 6.0);
        let curls = [Some(0.2), Some(0.4), Some(0.6), Some(0.3), Some(0.5)];
        let spread = [None, Some(0.2), None, Some(-0.1), None];
        let (driver, _) = h.driver(side);
        let request = driver.compose_request(
            &context,
            &f.u,
            &f.l,
            &f.h,
            Some(&f.palm),
            0.5,
            0.0,
            &curls,
            &spread,
            false,
        );
        let palm = request.palm.expect("canonical endpoint lost its palm");
        assert!(palm.distance_to(&f.palm) < EXACT);
        h.capture_volume_frame(side);
        let (driver, anat) = h.driver(side);
        let mut q = [0.0; DOFS];
        driver.configuration_to_q(&configuration, &mut q);
        assert!(driver.validate_locked_pose(
            anat,
            &q,
            &context,
            &curls,
            &spread,
            DriverOutput::Bridge
        ));
    }
}

#[test]
fn retains_the_fk_palm_for_a_regular_wrist() {
    for (flex, deviation) in [(0.0, 0.0), (PI / 3.0, 0.0), (0.0, PI / 9.0), (4e-5, -2e-5)] {
        let (mut h, context, _, f) = transport(Side::R, flex, deviation);
        let (driver, _) = h.driver(Side::R);
        let request = driver.compose_request(
            &context,
            &f.u,
            &f.l,
            &f.h,
            Some(&f.palm),
            0.5,
            0.0,
            &EMPTY_SPEC,
            &EMPTY_SPEC,
            false,
        );
        let palm = request.palm.expect("regular wrist request lost its palm");
        assert!(palm.distance_to(&f.palm) < EXACT);
        assert!(request.hand.distance_to(&f.h) < EXACT);
    }
}

#[test]
fn keeps_a_finite_request_at_an_unsupported_wrist() {
    for kind in ["opposite", "right angle flexion", "right angle deviation"] {
        let (mut h, context, _, f) = transport(Side::R, 0.0, 0.0);
        let hand = match kind {
            "opposite" => *f.l.clone().negate(),
            "right angle flexion" => f.palm,
            _ => *Vec3::default().cross_vectors(&f.palm, &f.l).normalize(),
        };
        let (driver, _) = h.driver(Side::R);
        let request = driver.compose_request(
            &context,
            &f.u,
            &f.l,
            &hand,
            None,
            0.0,
            0.4,
            &EMPTY_SPEC,
            &EMPTY_SPEC,
            false,
        );
        let finite = |v: &Vec3| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
        assert!(finite(&request.hand), "{kind}");
        if let Some(palm) = request.palm {
            assert!(finite(&palm), "{kind}");
            assert!(
                (hypot(&[palm.x, palm.y, palm.z]) - 1.0).abs() < EXACT,
                "{kind}"
            );
            assert!(palm.dot(&request.hand).abs() < EXACT, "{kind}");
        }
    }
}

// --- tests/rig/arm-clearance-keys.test.ts ---------------------------------------------------
//
// "reads each point identity once per repeated sample" counts reads of the TS string id,
// and the renamed half of the reorder case renames TS ids, which a point here does not have.

fn scenario(side: Side) -> (Driven, Vec<ArmPathPoint>, Vec<ArmPathClearance>) {
    let mut h = Driven::new();
    let context = h.context(side);
    h.capture_volume_frame(side);
    let (driver, anat) = h.driver(side);
    let accepted = driver.accepted_configuration;
    driver.request_for_configuration(&accepted, &context, &EMPTY_SPEC, &EMPTY_SPEC);
    let q = driver.accepted_q;
    assert!(driver.validate_locked_pose(
        anat,
        &q,
        &context,
        &EMPTY_SPEC,
        &EMPTY_SPEC,
        DriverOutput::Bridge
    ));
    let points = driver.bridge_output.points.clone();
    let rows = vec![ArmPathClearance::default(); driver.environment.row_count];
    (h, points, rows)
}

fn keys_of(points: &[ArmPathPoint]) -> Vec<Option<ClearanceKey>> {
    points
        .iter()
        .flat_map(|p| [0, 1, 2].map(|s| Some(clearance_key(point_id(p), s))))
        .collect()
}

#[test]
fn preserves_row_values_and_order_across_reordered_points() {
    for side in SIDES {
        let (mut h, points, mut rows) = scenario(side);
        let (driver, anat) = h.driver(side);
        driver.sample_environment(anat, &points, &mut rows);
        let baseline = rows.clone();
        assert_eq!(
            baseline.iter().map(|r| r.key).collect::<Vec<_>>(),
            keys_of(&points)
        );
        let reordered: Vec<ArmPathPoint> = points.iter().rev().copied().collect();
        driver.sample_environment(anat, &reordered, &mut rows);
        for row in &rows {
            let prior = baseline
                .iter()
                .find(|r| r.key == row.key)
                .expect("a known key");
            assert_eq!(
                *row,
                ArmPathClearance {
                    point_index: row.point_index,
                    ..*prior
                }
            );
        }
        assert_eq!(
            rows.iter().map(|r| r.key).collect::<Vec<_>>(),
            keys_of(&reordered)
        );
        assert_eq!(
            rows.iter().map(|r| r.point_index).collect::<Vec<_>>(),
            (0..reordered.len())
                .flat_map(|i| [Some(i); 3])
                .collect::<Vec<_>>()
        );
        driver.sample_environment(anat, &points, &mut rows);
        assert_eq!(rows, baseline);
    }
}

#[test]
fn refreshes_geometry_while_retaining_the_point_keys() {
    let (mut h, mut points, mut rows) = scenario(Side::R);
    let (driver, anat) = h.driver(Side::R);
    driver.sample_environment(anat, &points, &mut rows);
    let baseline = rows.clone();
    let index = rows
        .iter()
        .position(|r| r.valid && r.key.is_some_and(|k| k % 3 == 0))
        .expect("a valid torso row");
    let point = rows[index].point_index.unwrap();
    points[point].position.x += 1.0;
    driver.sample_environment(anat, &points, &mut rows);
    assert_eq!(
        rows.iter().map(|r| r.key).collect::<Vec<_>>(),
        baseline.iter().map(|r| r.key).collect::<Vec<_>>()
    );
    assert_ne!(rows[index].distance, baseline[index].distance);
    let changed = rows.clone();
    driver.sample_environment(anat, &points, &mut rows);
    assert_eq!(rows, changed);
}

// --- tests/rig/arm-path.test.ts "settles to the box optimum" ----------------------------------

fn request_of(s: &mut Stream) -> ArmPathRequest {
    ArmPathRequest {
        wrist: s.vec3(),
        hand: s.vec3(),
        palm: s.opt_vec3(),
        elbow: s.opt_vec3(),
        curls: s.spec(),
        spread: s.spec(),
    }
}

fn pose_of(s: &mut Stream) -> Option<VolumePose> {
    s.flag().then(|| VolumePose {
        o: s.vec3(),
        up: s.vec3(),
        right: s.vec3(),
        fwd: s.vec3(),
    })
}

/// The TS run's last plan after 140 frames of `cover`, with what the environment held then,
/// from `tests/corpora/rig-d-battery-box`; every plan to the box minimum and every probe
/// around it replay bit for bit, and no probe inside the box improves on it.
#[test]
fn settles_to_the_box_optimum() {
    let corpus = Corpus::load("rig-d-battery-box");
    let case = corpus.case(0);
    let mut s = Stream::new(case.output("stream"));
    s.what = "box".to_string();
    let mut h = Driven::new();
    let definition = {
        let d = h.drivers[1].as_ref().unwrap();
        hash_halves(&definition_values(&d.calibration, &d.hand_geometry))
    };
    s.same(&definition, "definition");
    let start = s.q();
    let context = context_of(&mut s);
    let request = request_of(&mut s);
    let held = request_of(&mut s);
    let frame = BodyVolumeFrame {
        torso: pose_of(&mut s),
        head: pose_of(&mut s),
    };
    if s.flag() {
        for i in 0..h.graph.len() as u32 {
            let (p, q, k) = (s.vec3(), s.quat(), s.vec3());
            h.graph.set_local_position(i, &p);
            h.graph.set_local_quaternion(i, &q);
            h.graph.set_local_scale(i, &k);
        }
        h.graph.update_matrix_world(0, true);
        h.anat.face_mut().expect("a face").refresh(&mut h.graph);
    }
    let (driver, anat) = h.driver(Side::R);
    driver.environment.volume_frame = frame;
    driver.request = held;

    let calls = s.index();
    let mut q = start;
    let mut status = ArmPathStatus::Progress;
    for _ in 0..calls {
        let bounds = *driver.fill_bounds(&q, 0.0, false);
        let mut environment = Sampling {
            state: &mut driver.environment,
            anat,
        };
        driver.solver.plan(
            &request,
            &q,
            &context,
            &bounds,
            &mut environment,
            &mut driver.output,
        );
        status = driver.output.status;
        q = driver.output.q;
        s.same(&q, "plan q");
        s.same(&[status as usize as f64], "plan status");
    }
    assert_eq!(status, ArmPathStatus::Stationary);

    let hand_length = h.profile.limb[Side::R as usize].tip[Finger::Middle as usize].unwrap();
    let (driver, anat) = h.driver(Side::R);
    let span = context.upper_length + context.lower_length + hand_length;
    let mut hand = request.hand;
    hand.normalize();
    let palm = request.palm.map(|p| {
        let mut n = p;
        n.add_scaled_vector(&hand, -p.dot(&hand)).normalize();
        n
    });
    let along = |from: &Vec3, dir: &Vec3| {
        let mut v = *from;
        v.add_scaled_vector(dir, hand_length);
        v
    };
    let mut targets = vec![request.wrist, along(&request.wrist, &hand)];
    if let Some(palm) = palm {
        targets.push(along(&request.wrist, &palm));
    }
    let calibration = driver.calibration.clone();
    let primary = |at: &[f64; DOFS]| {
        let mut c = ArmConfiguration::default();
        configuration_from_q(at, &mut c);
        let mut fk = ArmForwardResult::default();
        forward_arm(&c, &calibration, &context, &mut fk);
        let reached = [
            fk.wrist,
            along(&fk.wrist, &fk.h),
            along(&fk.wrist, &fk.palm),
        ];
        let mut sum = 0.0;
        for (t, r) in targets.iter().zip(reached) {
            let d = t.distance_to(&r) / span;
            sum += d * d;
        }
        sum
    };
    let at_end = primary(&q);
    s.same(&[at_end], "primary");
    let bounds = *driver.fill_bounds(&q, 0.0, false);
    let (mut probed, mut better) = (0, 0);
    for dof in 0..DOFS {
        for sign in [-1.0, 1.0] {
            let mut moved = q;
            moved[dof] += sign * 1e-3;
            if moved[dof] < bounds.lower[dof] || moved[dof] > bounds.upper[dof] {
                s.same(&[-1.0, 0.0], "probe");
                continue;
            }
            if !driver.validate_locked_pose(
                anat,
                &moved,
                &context,
                &request.curls,
                &request.spread,
                DriverOutput::Bridge,
            ) {
                s.same(&[0.0, 0.0], "probe");
                continue;
            }
            probed += 1;
            let drop = at_end - primary(&moved);
            s.same(&[1.0, drop], "probe");
            if drop > EPSILON_2_3 * js_max(1.0, at_end) {
                better += 1;
            }
        }
    }
    assert!(s.done());
    assert!(probed > 0);
    assert_eq!(better, 0);
}
