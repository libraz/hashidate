// One arm, measured and bounded.
//
// Everything here goes in as world directions and comes back as a reading, so
// the properties worth pinning are about the *frame* the reading is taken in and
// about which quantity a given defect shows up as — not about any one number.
use super::super::cost::ReadingId;
use super::super::strain::{StrainZone, zone_of};
use super::super::testkit::{Body, body, close, swung};
use super::*;

/// Angles are built from exact trigonometry, so a reading is exact to rounding.
const EXACT: f64 = 1e-9;
/// A clamp that has already run has nothing left to do, to within rounding.
const IDEMPOTENT: f64 = 1e-9;
/// Half a degree: below this an angle is "near zero" for a pose stated as exact.
const NEAR_ZERO: f64 = 0.0087;

fn row(b: &mut Body, id: ReadingId) -> Reading {
    b.anat.report()[id as usize]
}

fn measure(b: &mut Body, side: Side, u: &Vec3, l: &Vec3, h: &Vec3) -> ArmMeasurement {
    *b.anat.measure(side, u, l, h, None, 0.0, 0.0)
}

fn neg(v: &Vec3) -> Vec3 {
    let mut out = *v;
    out.negate();
    out
}

#[test]
fn measure_reads_a_hanging_arm_as_no_elevation_and_a_raised_one_as_ninety() {
    let mut b = body();
    let down = b.down;
    for side in Side::BOTH {
        let hanging = measure(&mut b, side, &down, &down, &down);
        assert!(hanging.elevation < NEAR_ZERO);
        let out = b.outward(side);
        let raised = measure(&mut b, side, &out, &out, &out);
        assert!((raised.elevation - PI / 2.0).abs() < EXACT);
        // Straight out to the side is plane 0, which is the abduction row.
        assert!(raised.plane.abs() < EXACT);
    }
}

#[test]
fn measure_takes_elevation_from_hanging_not_from_the_bind_pose() {
    let mut b = body();
    let (down, up, out) = (b.down, b.up, b.outward(Side::L));
    close(
        measure(&mut b, Side::L, &out, &out, &out).elevation,
        PI / 2.0,
        9,
    );
    close(
        measure(&mut b, Side::L, &down, &down, &down).elevation,
        0.0,
        9,
    );
    close(measure(&mut b, Side::L, &up, &up, &up).elevation, PI, 9);
}

#[test]
fn measure_mirrors_the_plane_so_one_table_serves_both_arms() {
    let mut b = body();
    let down = b.down;
    let angle = 0.8;
    let lu = swung(&down, &b.outward(Side::L), angle);
    let left = measure(&mut b, Side::L, &lu, &down, &down);
    let ru = swung(&down, &b.outward(Side::R), angle);
    let right = measure(&mut b, Side::R, &ru, &down, &down);
    close(right.elevation, left.elevation, 9);
    close(right.plane, left.plane, 9);
}

#[test]
fn measure_leaves_the_plane_of_a_hanging_arm_unmeasured() {
    let mut b = body();
    let down = b.down;
    measure(&mut b, Side::L, &down, &down, &down);
    // Nothing is derived from the horizontal residue, because there is none.
    assert_eq!(b.anat.m.plane, 0.0);
    let plane = row(&mut b, ReadingId::Plane);
    assert!(!plane.measured);
    assert_eq!(plane.strain, 0.0);
    // Elevation, by contrast, is determined by this pose and is reported as such.
    assert!(row(&mut b, ReadingId::Elevation).measured);
}

#[test]
fn measure_fades_humeral_rotation_out_on_a_straight_arm() {
    let mut b = body();
    let (down, fwd) = (b.down, b.fwd);
    // An arm resting at the side carries about eleven degrees of elbow bend.
    // Whichever way that little bend happens to point, it says nothing about
    // how the humerus is rotated.
    for toward in [fwd, neg(&fwd), b.outward(Side::L)] {
        let fore = swung(&down, &toward, 0.192);
        let m = measure(&mut b, Side::L, &down, &fore, &fore);
        close(m.elbow, 0.192, 9);
        assert_eq!(m.rotation_read, 0.0);
        assert_eq!(m.rotation, 0.0);
        assert_eq!(b.anat.score().rotation, 0.0);
        let rotation = row(&mut b, ReadingId::Rotation);
        assert_eq!(rotation.zone, StrainZone::Natural);
        assert!(!rotation.measured);
    }
}

#[test]
fn measure_trusts_the_rotation_once_the_elbow_carries_it() {
    let mut b = body();
    let (down, out) = (b.down, b.outward(Side::L));
    let mut read = |bend: f64| {
        let fore = swung(&down, &out, bend);
        measure(&mut b, Side::L, &down, &fore, &fore).rotation_read
    };
    // Nothing below fifteen degrees, rising to full trust by forty-five.
    assert_eq!(read(0.26 - 1e-6), 0.0);
    close(read(0.26 + 0.26), 0.5, 6);
    assert_eq!(read(0.78 + 1e-6), 1.0);
    assert_eq!(read(1.5), 1.0);
}

#[test]
fn measure_reports_a_deliberate_humeral_roll_on_a_straight_arm() {
    let mut b = body();
    let down = b.down;
    // Applied twist is known exactly, unlike the kind inferred from the elbow,
    // so it carries its own confidence.
    let m = *b.anat.measure(Side::L, &down, &down, &down, None, 0.0, 0.7);
    close(m.rotation, 0.7, 9);
    assert_eq!(m.rotation_read, 1.0);
    assert!(row(&mut b, ReadingId::Rotation).measured);
}

#[test]
fn measure_catches_a_backwards_elbow_as_a_shoulder_rotation() {
    let mut b = body();
    let (down, fwd) = (b.down, b.fwd);
    let fore = swung(&down, &neg(&fwd), 1.047);
    let m = measure(&mut b, Side::L, &down, &fore, &fore);
    let strain = *b.anat.score();
    let t = JointTable::human();
    // The elbow itself is at a perfectly ordinary sixty degrees of flexion, so
    // the flexion limit has nothing to say about it.
    close(m.elbow, 1.047, 9);
    assert!(m.elbow < t.elbow.flexion.free[1]);
    assert_eq!(strain.elbow, 0.0);
    assert_eq!(row(&mut b, ReadingId::Elbow).zone, StrainZone::Natural);
    // The defect lands on the shoulder instead: a rotation no shoulder has.
    assert!(m.rotation.abs() > PI - 0.01);
    assert!(m.rotation.abs() > t.shoulder.rotation.max[1]);
    assert_eq!(m.rotation_read, 1.0);
    assert_eq!(strain.rotation, 1.0);
    assert_eq!(row(&mut b, ReadingId::Rotation).zone, StrainZone::Limit);
    // A forwards bend of the same size is the normal elbow, and is free.
    let forwards = swung(&down, &fwd, 1.047);
    measure(&mut b, Side::L, &down, &forwards, &forwards);
    assert!(b.anat.m.rotation.abs() < EXACT);
    assert_eq!(b.anat.score().rotation, 0.0);
}

#[test]
fn measure_reads_a_raised_elbow_the_shoulder_carried_up_as_unrotated() {
    for side in Side::BOTH {
        let mut b = body();
        let (down, up, fwd) = (b.down, b.up, b.fwd);
        // Flexing a bent arm forward with no humeral rotation carries the forearm
        // with it: forward when hanging, up at horizontal, back over the shoulder.
        for deg in (0..=120).step_by(2) {
            let phi = (deg as f64 * PI) / 180.0;
            let u = swung(&down, &fwd, phi);
            let bend = swung(&fwd, &up, phi);
            let l = swung(&u, &bend, 1.0);
            let m = measure(&mut b, side, &u, &l, &l);
            assert!(m.rotation.abs() < NEAR_ZERO, "{deg} degrees of flexion");
        }
    }
}

#[test]
fn measure_keeps_an_outward_rotation_outward_past_the_horizontal() {
    for side in Side::BOTH {
        let mut b = body();
        let (down, up, fwd, out) = (b.down, b.up, b.fwd, b.outward(side));
        for deg in (0..=150).step_by(2) {
            let theta = (deg as f64 * PI) / 180.0;
            let u = swung(&down, &out, theta);
            // The outside of the arm, carried up with it.
            let outside = swung(&out, &up, theta);
            let l = swung(&u, &swung(&fwd, &outside, 0.5), 1.0);
            let m = measure(&mut b, side, &u, &l, &l);
            assert!(
                (m.rotation - 0.5).abs() < 5e-7,
                "{deg} degrees of abduction"
            );
        }
    }
}

#[test]
fn measure_scores_a_free_wrist_as_flexion_and_a_stated_palm_as_a_split() {
    let mut b = body();
    let (down, fwd) = (b.down, b.fwd);
    let hand = swung(&down, &fwd, 0.5);
    let free = measure(&mut b, Side::L, &down, &down, &hand);
    close(free.wrist_flex, 0.5, 9);
    assert_eq!(free.wrist_dev, 0.0);
    // With the palm named, the same bend splits into the two planes.
    let palm = b.outward(Side::L);
    let stated = *b
        .anat
        .measure(Side::L, &down, &down, &hand, Some(&palm), 0.0, 0.0);
    close(hypot(&[stated.wrist_flex, stated.wrist_dev]), 0.5, 9);
    assert!(stated.wrist_dev.abs() > 0.1);
}

/// The out-of-range pose both `clamp` tests start from.
fn out_of_range(b: &Body) -> (Vec3, Vec3, Vec3, Vec3) {
    let upper = b.up;
    let fore = swung(&upper, &b.fwd, 2.97);
    let hand = swung(&fore, &b.outward(Side::L), 1.4);
    (upper, fore, hand, b.fwd)
}

#[test]
fn clamp_pulls_an_out_of_range_pose_back_inside_the_stops() {
    let mut b = body();
    // No arm context, so this is the angular clamp alone; the trunk escape has
    // nothing to push out of.
    b.anat.clear_arm();
    let (mut upper, mut fore, mut hand, palm) = out_of_range(&b);
    let t = JointTable::human();
    let before = *b
        .anat
        .measure(Side::L, &upper, &fore, &hand, Some(&palm), 0.0, 0.0);
    assert!(before.elevation > elevation_ceiling(before.plane, &t.shoulder.elevation).max);
    assert!(before.elbow > t.elbow.flexion.max[1]);
    b.anat
        .clamp(Side::L, &mut upper, &mut fore, &mut hand, Some(&palm));
    let after = *b
        .anat
        .measure(Side::L, &upper, &fore, &hand, Some(&palm), 0.0, 0.0);
    assert!(after.elevation <= elevation_ceiling(after.plane, &t.shoulder.elevation).max + EXACT);
    assert!(after.elbow <= t.elbow.flexion.max[1] + EXACT);
    assert!(after.wrist_flex <= t.wrist.flexion.max[1] + EXACT);
    assert!(after.wrist_flex >= t.wrist.flexion.max[0] - EXACT);
    assert!(after.wrist_dev <= t.wrist.deviation.max[1] + EXACT);
    assert!(after.wrist_dev >= t.wrist.deviation.max[0] - EXACT);
    for v in [upper, fore, hand] {
        assert!((v.length() - 1.0).abs() < EXACT);
    }
}

#[test]
fn clamp_has_nothing_left_to_do_on_a_second_pass() {
    let mut b = body();
    b.anat.clear_arm();
    let (mut upper, mut fore, mut hand, palm) = out_of_range(&b);
    b.anat
        .clamp(Side::L, &mut upper, &mut fore, &mut hand, Some(&palm));
    let once = [upper, fore, hand];
    b.anat
        .clamp(Side::L, &mut upper, &mut fore, &mut hand, Some(&palm));
    assert!(upper.distance_to(&once[0]) < IDEMPOTENT);
    assert!(fore.distance_to(&once[1]) < IDEMPOTENT);
    assert!(hand.distance_to(&once[2]) < IDEMPOTENT);
}

#[test]
fn clamp_brings_the_rotation_stop_in_as_the_elbow_bends() {
    let mut b = body();
    b.anat.clear_arm();
    // Bent back and inward from a hanging arm: well past the inward stop, and
    // only readable once the elbow carries enough bend to read it from.
    let inward = neg(&b.outward(Side::L));
    let bend = swung(&neg(&b.fwd), &inward, 0.6);
    let stop = JointTable::human().shoulder.rotation.max[0];
    let mut prev: Option<Vec3> = None;
    let mut worst: f64 = 0.0;
    let mut flex = 0.1;
    while flex <= 1.2 {
        let mut upper = b.down;
        let mut fore = swung(&upper, &bend, flex);
        let mut hand = fore;
        b.anat
            .clamp(Side::L, &mut upper, &mut fore, &mut hand, None);
        if let Some(prev) = prev {
            worst = js_max(worst, fore.angle_to(&prev));
        }
        prev = Some(fore);
        if flex > 0.8 {
            let m = measure(&mut b, Side::L, &upper, &fore, &hand);
            close(m.rotation, stop, 6);
        }
        flex += 0.01;
    }
    // The input moves a hundredth of a radian a step.
    assert!(worst < 0.03);
}

#[test]
fn clamp_leaves_a_pose_already_inside_the_stops_untouched() {
    let mut b = body();
    b.anat.clear_arm();
    let mut upper = swung(&b.down, &b.fwd, 0.6);
    let mut fore = swung(&upper, &b.fwd, 0.8);
    let mut hand = swung(&fore, &b.fwd, 0.2);
    let before = [upper, fore, hand];
    b.anat
        .clamp(Side::L, &mut upper, &mut fore, &mut hand, None);
    assert!(upper.distance_to(&before[0]) < IDEMPOTENT);
    assert!(fore.distance_to(&before[1]) < IDEMPOTENT);
    assert!(hand.distance_to(&before[2]) < IDEMPOTENT);
}

#[test]
fn clamp_keeps_shoulder_forearm_and_hand_relief_on_their_own_paths() {
    let mut b = body();
    let chest = b.chest();
    let (s, la, lf, lh) = super::super::testkit::arm_of(&mut b.graph, &b.profile, Side::L);
    let (up, right, fwd) = (*b.anat.up(), *b.anat.right(), *b.anat.fwd());
    let lateral = b.outward(Side::L);
    let down = b.down;
    let mut make = || {
        let mut volumes = BodyVolumes::new(
            &b.profile,
            &mut b.graph,
            b.profile.body.as_ref(),
            up,
            right,
            fwd,
        );
        volumes.update(&mut b.graph, chest);
        volumes.set_arm(&s, la, lf, lh);
        volumes
    };

    let mut shoulder = swung(&right, &down, 0.3);
    assert!(make().clear(&mut shoulder, None, None, &lateral, false));
    close(shoulder.x, 0.38325925651165155, 12);
    close(shoulder.y, -0.9236408080515586, 12);

    let mut forearm = swung(&right, &down, 0.8);
    let mut forearm_upper = down;
    assert!(make().clear(
        &mut forearm_upper,
        Some(&mut forearm),
        None,
        &lateral,
        false
    ));
    assert!(forearm_upper.distance_to(&down) < EXACT);
    close(forearm.x, 0.4849895736464871, 12);
    close(forearm.y, -0.8745199331371462, 12);

    let mut hand_upper = down;
    let mut hand_forearm = swung(&right, &down, 0.3);
    let mut hand = hand_forearm;
    assert!(make().clear(
        &mut hand_upper,
        Some(&mut hand_forearm),
        Some(&mut hand),
        &lateral,
        true
    ));
    assert!(hand_upper.distance_to(&down) < EXACT);
    close(hand_forearm.x, 0.955336489125606, 12);
    close(hand_forearm.y, -0.29552020666133955, 12);
    close(hand.x, 0.9999999997684746, 12);
    close(hand.y, -0.00002151861722310047, 12);
}

#[test]
fn cost_is_free_hanging_and_dearer_overhead() {
    let mut b = body();
    b.place_arm(Side::L);
    let (down, up) = (b.down, b.up);
    measure(&mut b, Side::L, &down, &down, &down);
    let hanging = b.anat.cost();
    measure(&mut b, Side::L, &up, &up, &up);
    let overhead = b.anat.cost();
    assert!(hanging.is_finite() && overhead.is_finite());
    assert!(hanging >= 0.0);
    assert!(overhead > hanging);
}

#[test]
fn cost_charges_gravity_from_hanging_so_a_horizontal_arm_is_not_free() {
    let mut b = body();
    b.place_arm(Side::L);
    let (down, outward) = (b.down, b.outward(Side::L));
    let mut cost = |angle: f64| {
        let upper = swung(&down, &outward, angle);
        measure(&mut b, Side::L, &upper, &upper, &upper);
        assert_eq!(b.anat.m.torso, 0.0);
        b.anat.cost()
    };
    // Straight out to the side is well inside every joint's range, so anything
    // it costs is the lift term alone.
    let (side, low, hanging) = (cost(PI / 2.0), cost(0.2), cost(0.0));
    assert!(side > low);
    assert!(low >= hanging);
}

#[test]
fn cost_is_much_higher_inside_the_body_than_for_any_joint_strain() {
    let mut b = body();
    b.place_arm(Side::L);
    let up = b.up;
    measure(&mut b, Side::L, &up, &up, &up);
    let overhead = b.anat.cost();
    // Across the midline and slightly down, which runs the upper arm through
    // the trunk while both of its ends stay outside it.
    let mut through = b.right;
    through.add_scaled_vector(&up, -0.3).normalize();
    measure(&mut b, Side::L, &through, &through, &through);
    let buried = b.anat.cost();
    assert!(b.anat.m.torso > 0.5);
    assert!(buried.is_finite());
    assert!(buried > overhead * 3.0);
    assert_eq!(row(&mut b, ReadingId::Torso).zone, StrainZone::Limit);
}

#[test]
fn cost_tells_a_shallow_penetration_from_a_deep_one() {
    let mut b = body();
    b.place_arm(Side::L);
    let (right, up) = (b.right, b.up);
    let mut cost = |inward: f64| {
        let mut dir = right;
        dir.multiply_scalar(inward)
            .add_scaled_vector(&up, -1.0)
            .normalize();
        measure(&mut b, Side::L, &dir, &dir, &dir);
        (b.anat.cost(), b.anat.m.torso)
    };
    let shallow = cost(0.25);
    let deep = cost(1.0);
    // Genuinely shallow against genuinely buried, rather than two saturated readings.
    assert!(shallow.1 > 0.0);
    assert!(shallow.1 < 0.2);
    assert!(deep.1 > shallow.1 + 0.3);
    // A slope, not a flat charge: the search has to be able to walk out the
    // shallow side.
    assert!(deep.0 > shallow.0);
}

#[test]
fn report_gives_one_row_per_dof_zoned_by_its_strain() {
    let mut b = body();
    b.place_arm(Side::L);
    let (down, up, fwd, outward) = (b.down, b.up, b.fwd, b.outward(Side::L));
    let poses = [
        ("hanging", down, down, down),
        ("abducted", outward, outward, outward),
        ("overhead", up, up, up),
        (
            "folded",
            down,
            swung(&down, &fwd, 2.9),
            swung(&down, &fwd, 2.9),
        ),
        (
            "behind",
            swung(&down, &neg(&fwd), 2.0),
            down,
            swung(&down, &outward, 1.2),
        ),
    ];
    for (label, upper, fore, hand) in poses {
        b.anat
            .measure(Side::L, &upper, &fore, &hand, Some(&outward), 0.0, 0.0);
        let rows = b.anat.report();
        let ids = rows.map(|r| r.id);
        assert_eq!(
            ids,
            [
                ReadingId::Elevation,
                ReadingId::Plane,
                ReadingId::Rotation,
                ReadingId::Elbow,
                ReadingId::Forearm,
                ReadingId::WristFlex,
                ReadingId::WristDev,
                ReadingId::Torso,
                ReadingId::Inboard,
            ]
        );
        for r in rows {
            assert_eq!(r.zone, zone_of(r.strain), "{label}/{:?} zone", r.id);
            assert!((0.0..=1.0).contains(&r.strain), "{label}/{:?}", r.id);
            assert!(r.deg.is_finite(), "{label}/{:?} deg", r.id);
            assert!(r.range[1] > r.range[0], "{label}/{:?} range", r.id);
        }
    }
}

#[test]
fn report_gives_angles_in_degrees_and_contact_as_percentages() {
    let mut b = body();
    b.place_arm(Side::L);
    let outward = b.outward(Side::L);
    measure(&mut b, Side::L, &outward, &outward, &outward);
    close(row(&mut b, ReadingId::Elevation).deg, 90.0, 6);
    assert!(!row(&mut b, ReadingId::Elevation).percent);
    assert!(row(&mut b, ReadingId::Torso).percent);
    assert!(row(&mut b, ReadingId::Inboard).percent);
}

#[test]
fn report_marks_the_torso_unmeasured_until_the_arm_is_placed() {
    let mut b = body();
    let down = b.down;
    b.anat.clear_arm();
    measure(&mut b, Side::L, &down, &down, &down);
    assert!(!row(&mut b, ReadingId::Torso).measured);
    b.place_arm(Side::L);
    measure(&mut b, Side::L, &down, &down, &down);
    assert!(row(&mut b, ReadingId::Torso).measured);
}

#[test]
fn the_axes_are_orthonormal_and_follow_the_chest() {
    let mut b = body();
    let (up, fwd, right) = (b.up, b.fwd, b.right);
    for v in [up, fwd, right] {
        close(v.length(), 1.0, 12);
    }
    assert!(up.dot(&fwd).abs() < 1e-12 && up.dot(&right).abs() < 1e-12);
    // The trunk origin is the chest's world position.
    let chest = b.chest();
    let at = b.graph.world_position(chest);
    assert_eq!(*b.anat.axis_o(), at);
    assert_eq!(rotation_trust(0.26), 0.0);
    assert_eq!(rotation_trust(0.78), 1.0);
}
