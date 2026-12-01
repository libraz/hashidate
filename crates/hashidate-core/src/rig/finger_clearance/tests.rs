use super::*;
use crate::anatomy::joints::FINGER_WIDTH;
use crate::rig::hands::EMPTY_SPEC;
use crate::rig::testkit::{avatar, bone, rest_of, rest_table};

struct Built {
    graph: Graph,
    profile: Profile,
    hands: Hands,
    anat: ArmAnatomy,
    rest: Vec<f64>,
    joints: JointTable,
}

fn built() -> Built {
    let (mut graph, profile) = avatar();
    let rest = rest_table(&graph);
    let hands = Hands::new(&profile, &mut graph);
    let mut anat = ArmAnatomy::new(&profile, &mut graph);
    assert!(anat.update(&mut graph));
    let joints = profile.anatomy.clone().unwrap_or_else(JointTable::human);
    Built {
        graph,
        profile,
        hands,
        anat,
        rest,
        joints,
    }
}

fn clearance_of(p: &Profile) -> impl Fn(Side) -> f64 + '_ {
    |side| 0.5 * FINGER_WIDTH * p.limb[side as usize].pitch.unwrap_or(0.0)
}

#[test]
fn caps_a_frames_turn_at_the_span_of_the_avatars_own_wrist_deviation_range() {
    let b = built();
    let [lo, hi] = JointTable::human().wrist.deviation.free;
    assert_eq!(
        FingerClearance::new(&b.profile, &b.hands, &b.anat, |_| 0.0).turn_max,
        hi - lo
    );

    let mut anatomy = JointTable::human();
    anatomy.wrist.deviation.free = [lo / 2.0, hi / 2.0];
    let mut p = b.profile.clone();
    p.anatomy = Some(anatomy);
    let mut g = b.graph;
    let anat = ArmAnatomy::new(&p, &mut g);
    assert_eq!(
        FingerClearance::new(&p, &b.hands, &anat, |_| 0.0).turn_max,
        (hi - lo) / 2.0
    );
}

#[test]
fn records_a_curled_hand_in_the_frame_it_reached() {
    // Two different hand orientations: the shape is measured in the frame each reached,
    // so it comes out the same and carries neither orientation.
    let mut shapes = Vec::new();
    for turn in [Vec3::new(0.3, -0.8, 0.2), Vec3::new(-0.9, 0.1, 0.6)] {
        let mut b = built();
        let hand = bone(&b.profile, BoneSlot::HandR);
        let mut q = b.graph.local_quaternion(hand);
        let mut axis = turn;
        axis.normalize();
        q.premultiply(Quat::default().set_from_axis_angle(&axis, turn.length()));
        b.graph.set_local_quaternion(hand, &q);
        let curls = [Some(0.4), Some(0.7), Some(0.55), Some(0.35), Some(0.2)];
        let spread = [None, Some(0.25), None, Some(-0.15), None];
        let rest = rest_of(&b.rest);
        b.hands.curl_hand(
            &b.profile,
            &b.joints,
            &mut b.graph,
            &rest,
            Side::R,
            &curls,
            &spread,
        );
        b.graph.update_matrix_world(0, true);
        let mut fingers =
            FingerClearance::new(&b.profile, &b.hands, &b.anat, clearance_of(&b.profile));
        let capacity = fingers.finger_shape[1].capacity();
        assert_eq!(capacity, shape_bound(&b.profile, Side::R));
        fingers.note_fingers(&b.profile, &mut b.graph, Side::R);
        assert_eq!(
            fingers.finger_shape[1].capacity(),
            capacity,
            "noting reallocated"
        );
        shapes.push(fingers.finger_shape(Side::R).to_vec());
    }
    assert!(shapes[0].len() > 10);
    assert_eq!(shapes[1].len(), shapes[0].len());
    let worst = shapes[0]
        .iter()
        .zip(&shapes[1])
        .map(|(a, b)| a.distance_to(b))
        .fold(0.0, js_max);
    assert!(
        worst < 1e-6,
        "largest finger-shape point differs by {worst} m"
    );
}

#[test]
fn turns_a_hand_with_its_fingers_in_the_face_no_further_than_its_cap() {
    let mut b = built();
    let p = b.profile.clone();
    let (head, lower, hand) = (
        bone(&p, BoneSlot::Head),
        bone(&p, BoneSlot::LowerArmR),
        bone(&p, BoneSlot::HandR),
    );
    let face = p.face.unwrap();
    b.graph.update_world_matrix(head, true, false, false);
    let head_world = b.graph.current_matrix_world(head);
    let mut target = face.mouth.unwrap();
    target.apply_matrix4(&head_world);
    let mut fwd = face.forward;
    fwd.transform_direction(&head_world);
    target.add_scaled_vector(&fwd, 0.35 * p.limb[1].tip[Finger::Middle as usize].unwrap());
    // Fingers aimed straight into the face.
    let hand_world = b.graph.world_quaternion(hand);
    let mut axis = p.rest_dir[BoneSlot::HandR as usize].unwrap();
    axis.apply_quaternion(&hand_world).normalize();
    let mut aim = fwd;
    aim.negate();
    let mut world = Quat::default();
    world
        .set_from_unit_vectors(&axis, &aim)
        .multiply(&hand_world);
    let mut local = b.graph.world_quaternion(lower);
    local.invert().multiply(&world);
    let mut to_lower = b.graph.current_matrix_world(lower);
    to_lower.invert();
    target.apply_matrix4(&to_lower);
    b.graph.set_local_position(hand, &target);
    b.graph.set_local_quaternion(hand, &local);

    let mut fingers = FingerClearance::new(&p, &b.hands, &b.anat, clearance_of(&p));
    let rest = rest_of(&b.rest);
    let rig = FingerRig {
        p: &p,
        joints: &b.joints,
        hands: &b.hands,
        rest_of: &rest,
    };
    fingers.curl_clear_of_face(
        &rig,
        &mut b.graph,
        &mut b.anat,
        Side::R,
        &EMPTY_SPEC,
        &EMPTY_SPEC,
    );
    let turned = b.graph.local_quaternion(hand).angle_to(&local);
    assert!(turned > 1e-6, "the hand turned");
    assert!(turned <= fingers.turn_max + 1e-9);
}

#[test]
fn frames_a_hand_by_its_pointing_direction_and_palm() {
    let mut point = Vec3::new(0.3, -2.0, 0.1);
    let palm = Vec3::new(0.0, 0.2, 1.0);
    let mut m = Mat3::default();
    let frame = *hand_frame(&mut point, &palm, &mut m).expect("a frame");
    assert!((point.length() - 1.0).abs() < 1e-12);
    let e = frame.elements;
    let column = |c: usize| Vec3::new(e[3 * c], e[3 * c + 1], e[3 * c + 2]);
    let (x, y, z) = (column(0), column(1), column(2));
    assert!(x.distance_to(&point) < 1e-12);
    assert!(x.dot(&y).abs() < 1e-12 && y.dot(&z).abs() < 1e-12 && x.dot(&z).abs() < 1e-12);
    assert!(y.dot(&palm) > 0.0);

    let mut tiny = Vec3::new(1e-7, 0.0, 0.0);
    assert!(hand_frame(&mut tiny, &palm, &mut m).is_none());
    assert_eq!(tiny, Vec3::new(1e-7, 0.0, 0.0));
    let mut up = Vec3::new(0.0, 2.0, 0.0);
    assert!(hand_frame(&mut up, &Vec3::new(0.0, -1.0, 1e-5), &mut m).is_none());
}
