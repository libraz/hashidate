use super::super::arm_configuration::{
    ArmCalibration, ArmCalibrationInput, ArmConfiguration, ArmDirections, ArmForwardContext,
    ArmForwardResult, BoneCalibrationInput, HandCalibrationInput, UpperCalibrationInput,
    bound_arm_configuration, capture_arm_calibration, configuration_of_directions, forward_arm,
};
use super::super::finger_axes::{FingerAxes, solve_finger_axes};
use super::super::hand_geometry::{
    ContactSurface, HandContact, HandContactCalibration, HandGeometryCalibration,
    HandGeometrySample, PalmRegion, capture_hand_contact_geometry, capture_hand_geometry,
    make_hand_geometry_sample, sample_hand_contact, sample_hand_geometry,
};
use super::super::hands::{FingerSpec, Hands};
use super::super::testkit::{avatar, fnv_f64s, graph_hash, rest_of, rest_table};
use super::{FingerClearance, FingerRig, hand_frame};
use crate::anatomy::arm::ArmAnatomy;
use crate::anatomy::joints::{FINGER_WIDTH, JointTable};
use crate::corpus_replay::{Case, Corpus};
use crate::math::{Mat3, Quat, Vec3};
use crate::profile::{Finger, Profile, Side};
use crate::scene::graph::Graph;
use core::f64::consts::PI;

const KINDS: [&str; 17] = [
    "axes.solve",
    "hands.build",
    "hands.curlHand",
    "hands.curlFinger",
    "update",
    "geometry.capture",
    "geometry.sample",
    "contact.capture",
    "contact.sample",
    "clearance.build",
    "clearance.note",
    "clearance.curl",
    "arm.calibrate",
    "arm.forward",
    "arm.bound",
    "arm.inverse",
    "hand.frame",
];
const FINGER_NAMES: [&str; 5] = ["thumb", "index", "middle", "ring", "little"];
const CONFIGURATION: [&str; 7] = [
    "shoulderPlane",
    "shoulderLift",
    "humeralRotation",
    "elbowFlex",
    "forearmRoll",
    "wristFlex",
    "wristDev",
];

struct Step<'c> {
    case: Case<'c>,
    n: usize,
    kind: &'static str,
}

impl Step<'_> {
    fn input(&self, name: &str) -> &[f64] {
        self.case.input(name)
    }

    fn scalar(&self, name: &str) -> f64 {
        self.case.scalar(name, false)
    }

    fn index(&self, name: &str) -> usize {
        let v = self.scalar(name);
        assert_eq!(v, v.trunc(), "{name}");
        v as usize
    }

    fn flag(&self, name: &str) -> bool {
        self.scalar(name) == 1.0
    }

    fn vec3(&self, name: &str) -> Vec3 {
        let v = self.input(name);
        Vec3::new(v[0], v[1], v[2])
    }

    fn quat(&self, name: &str) -> Quat {
        let v = self.input(name);
        Quat::new(v[0], v[1], v[2], v[3])
    }

    fn opt_vec3(&self, name: &str) -> Option<Vec3> {
        self.flag(&format!("{name}.present"))
            .then(|| self.vec3(name))
    }

    fn side(&self) -> Side {
        Side::BOTH[self.index("side")]
    }

    fn spec(&self, name: &str) -> FingerSpec {
        let mut out = [None; 5];
        for (f, finger) in FINGER_NAMES.iter().enumerate() {
            let at = format!("{name}.{finger}");
            if self.flag(&format!("{at}.present")) {
                out[f] = Some(self.scalar(&at));
            }
        }
        out
    }

    fn configuration(&self, name: &str) -> ArmConfiguration {
        let v = |field: &str| self.scalar(&format!("{name}.{field}"));
        ArmConfiguration {
            shoulder_plane: v(CONFIGURATION[0]),
            shoulder_lift: v(CONFIGURATION[1]),
            humeral_rotation: v(CONFIGURATION[2]),
            elbow_flex: v(CONFIGURATION[3]),
            forearm_roll: v(CONFIGURATION[4]),
            wrist_flex: v(CONFIGURATION[5]),
            wrist_dev: v(CONFIGURATION[6]),
        }
    }

    fn context(&self) -> ArmForwardContext {
        ArmForwardContext {
            side: Side::BOTH[self.index("context.side")],
            shoulder: self.vec3("context.shoulder"),
            upper_length: self.scalar("context.upperLength"),
            lower_length: self.scalar("context.lowerLength"),
            up: self.vec3("context.up"),
            right: self.vec3("context.right"),
            forward: self.vec3("context.forward"),
            upper_parent_world: self.quat("context.upperParentWorld"),
        }
    }

    fn same(&self, got: &[f64], name: &str) {
        let want = self.case.output(name);
        let g: Vec<u64> = got.iter().map(|v| v.to_bits()).collect();
        let w: Vec<u64> = want.iter().map(|v| v.to_bits()).collect();
        assert_eq!(
            g, w,
            "step {} ({}): {name}: {got:?} against {want:?}",
            self.n, self.kind
        );
    }

    fn same_bool(&self, b: bool, name: &str) {
        self.same(&[if b { 1.0 } else { 0.0 }], name);
    }

    fn same_hash(&self, h: u64, name: &str) {
        self.same(&[(h >> 32) as f64, (h & 0xffff_ffff) as f64], name);
    }

    fn same_list(&self, values: &[&[f64]], name: &str) {
        self.same(&[values.len() as f64], &format!("{name}.len"));
        for (k, v) in values.iter().enumerate() {
            self.same(v, &format!("{name}[{k}]"));
        }
    }

    fn same_vecs(&self, values: &[Vec3]) {
        let flat: Vec<[f64; 3]> = values.iter().map(|v| [v.x, v.y, v.z]).collect();
        let refs: Vec<&[f64]> = flat.iter().map(|v| &v[..]).collect();
        self.same_list(&refs, "vecs");
    }

    fn same_quats(&self, values: &[Quat]) {
        let flat: Vec<[f64; 4]> = values.iter().map(|q| [q.x, q.y, q.z, q.w]).collect();
        let refs: Vec<&[f64]> = flat.iter().map(|v| &v[..]).collect();
        self.same_list(&refs, "quats");
    }

    fn same_nums(&self, values: &[f64]) {
        let refs: Vec<&[f64]> = values.iter().map(core::slice::from_ref).collect();
        self.same_list(&refs, "nums");
    }

    /// Each listed node's quaternion; the hash holds the rest of every node's state.
    fn same_touched(&self, g: &Graph, nodes: &[u32]) {
        self.same(&[nodes.len() as f64], "touched.len");
        for (k, &node) in nodes.iter().enumerate() {
            self.same(&[f64::from(node)], &format!("touched[{k}].node"));
            let i = 4 * node as usize;
            self.same(&g.quaternion[i..i + 4], &format!("touched[{k}].quaternion"));
        }
    }
}

/// The finger chains of one side, thumb first.
fn finger_bones(p: &Profile, side: Side) -> Vec<u32> {
    Finger::ALL
        .iter()
        .flat_map(|&f| p.finger(f, side).iter().copied())
        .collect()
}

fn present(into: &mut Vec<f64>, v: Option<&Vec3>) {
    match v {
        Some(v) => into.extend([1.0, v.x, v.y, v.z]),
        None => into.push(0.0),
    }
}

fn present_number(into: &mut Vec<f64>, v: Option<f64>) {
    match v {
        Some(v) => into.extend([1.0, v]),
        None => into.push(0.0),
    }
}

fn quat_values(q: &Quat) -> [f64; 4] {
    [q.x, q.y, q.z, q.w]
}

fn axes_digest(p: &Profile, axes: &FingerAxes) -> u64 {
    let mut v = Vec::new();
    for side in Side::BOTH {
        for f in Finger::ALL {
            for &b in p.finger(f, side) {
                present(&mut v, axes.axis(b));
                present(&mut v, axes.splay_axis(b));
                present_number(&mut v, axes.opposition_sign[b as usize]);
            }
        }
    }
    for side in Side::BOTH {
        present(&mut v, axes.palm_local[side as usize].as_ref());
    }
    fnv_f64s(&v)
}

fn geometry_digest(g: &HandGeometryCalibration) -> u64 {
    let mut v = Vec::new();
    present_number(&mut v, g.hand_present.map(|b| if b { 1.0 } else { 0.0 }));
    v.extend([g.metric_scale, g.points.len() as f64]);
    for point in &g.points {
        v.extend([
            point.finger as usize as f64,
            point.joint_index as f64,
            if point.tip { 1.0 } else { 0.0 },
        ]);
        match &point.nodes {
            Some(nodes) => {
                v.extend([1.0, nodes.len() as f64]);
                for node in nodes {
                    v.extend([node.position.x, node.position.y, node.position.z]);
                    v.extend(quat_values(&node.rest));
                    v.extend([node.scale.x, node.scale.y, node.scale.z]);
                    present(&mut v, node.curl_axis.as_ref());
                    present(&mut v, node.splay_axis.as_ref());
                    present_number(&mut v, node.joint_index.map(|i| i as f64));
                }
            }
            None => v.push(0.0),
        }
        present_number(&mut v, point.previous_point.map(|i| i as f64));
        present_number(&mut v, point.last_point.map(|i| i as f64));
    }
    fnv_f64s(&v)
}

fn contact_digest(c: &HandContactCalibration) -> u64 {
    let mut v = Vec::new();
    present(&mut v, c.palm_normal.as_ref());
    present(&mut v, c.palm_center.as_ref());
    v.push(c.segments.len() as f64);
    for segment in &c.segments {
        v.extend([
            segment.finger as usize as f64,
            f64::from(segment.segment),
            segment.start as f64,
            segment.end as f64,
        ]);
        present(&mut v, segment.normal.as_ref());
    }
    fnv_f64s(&v)
}

fn calibration_digest(c: &ArmCalibration) -> u64 {
    let mut v = Vec::new();
    v.extend([c.upper.axis.x, c.upper.axis.y, c.upper.axis.z]);
    v.extend(quat_values(&c.upper.rest));
    v.extend([c.upper.front.x, c.upper.front.y, c.upper.front.z]);
    v.extend([c.lower.axis.x, c.lower.axis.y, c.lower.axis.z]);
    v.extend(quat_values(&c.lower.rest));
    v.extend([c.hand.axis.x, c.hand.axis.y, c.hand.axis.z]);
    v.extend(quat_values(&c.hand.rest));
    v.extend([c.hand.palm.x, c.hand.palm.y, c.hand.palm.z]);
    v.push(c.radial_sign);
    fnv_f64s(&v)
}

/// `ARM_JOINTS` in the recorder: the human table, a wrist past the exact inverse's domain,
/// and a forearm that rolls more than a turn.
fn arm_joints(index: usize) -> JointTable {
    let mut joints = JointTable::human();
    match index {
        0 => {}
        1 => {
            joints.wrist.flexion.max = [-PI / 2.0, PI / 2.0];
            joints.wrist.deviation.max = [0.0, 0.0];
        }
        2 => joints.elbow.rotation.max = [-7.0, 7.0],
        _ => panic!("no joint table {index}"),
    }
    joints
}

fn configuration_values(c: &ArmConfiguration) -> [f64; 7] {
    [
        c.shoulder_plane,
        c.shoulder_lift,
        c.humeral_rotation,
        c.elbow_flex,
        c.forearm_roll,
        c.wrist_flex,
        c.wrist_dev,
    ]
}

#[test]
fn replays_the_ts_fingers_and_arm_configuration_bit_for_bit() {
    let corpus = Corpus::load("rig-b-battery");
    let (mut g, p) = avatar();
    let rest = rest_table(&g);
    let rest_q = rest_of(&rest);
    let rest_opt = |i: u32| Some(rest_q(i));
    let joints = p.anatomy.clone().unwrap_or_else(JointTable::human);
    let clearance_of = |side: Side| 0.5 * FINGER_WIDTH * p.limb[side as usize].pitch.unwrap_or(0.0);
    let mut axes: Option<FingerAxes> = None;
    let mut hands: Option<Hands> = None;
    let mut geometry: [Option<HandGeometryCalibration>; 2] = [None, None];
    let mut samples: [Option<HandGeometrySample>; 2] = [None, None];
    let mut contacts: [Option<HandContactCalibration>; 3] = [None, None, None];
    let mut anat: Option<ArmAnatomy> = None;
    let mut fingers: Option<FingerClearance> = None;
    let mut calibrations: [Option<ArmCalibration>; 4] = [None, None, None, None];
    let mut seen = [0; 17];

    for (n, case) in corpus.iter().enumerate() {
        let k = case.scalar("kind", false) as usize;
        seen[k] += 1;
        let s = Step {
            case,
            n,
            kind: KINDS[k],
        };
        if s.flag("set.present") {
            let node = s.index("set.node");
            g.position[3 * node..3 * node + 3].copy_from_slice(s.input("set.position"));
            g.quaternion[4 * node..4 * node + 4].copy_from_slice(s.input("set.quaternion"));
        }
        if s.flag("update") {
            g.update_matrix_world(0, true);
        }
        match s.kind {
            "axes.solve" => {
                let solved = solve_finger_axes(&p, &mut g);
                s.same_hash(axes_digest(&p, &solved), "digest");
                axes = Some(solved);
            }
            "hands.build" => hands = Some(Hands::new(&p, &mut g)),
            "hands.curlHand" => {
                let side = s.side();
                hands.as_ref().unwrap().curl_hand(
                    &p,
                    &joints,
                    &mut g,
                    &rest_q,
                    side,
                    &s.spec("spec"),
                    &s.spec("spread"),
                );
                s.same_touched(&g, &finger_bones(&p, side));
            }
            "hands.curlFinger" => {
                let side = s.side();
                hands.as_ref().unwrap().curl_finger(
                    &p,
                    &joints,
                    &mut g,
                    &rest_q,
                    Finger::ALL[s.index("finger")],
                    side,
                    s.scalar("amount"),
                    s.scalar("spreadAmount"),
                );
                s.same_touched(&g, &finger_bones(&p, side));
            }
            "update" => g.update_matrix_world(0, true),
            "geometry.capture" => {
                let side = s.side();
                let captured = capture_hand_geometry(
                    &p,
                    &g,
                    side,
                    &rest_opt,
                    axes.as_ref().unwrap(),
                    &joints,
                    s.scalar("metricScale"),
                );
                s.same_hash(geometry_digest(&captured), "digest");
                samples[side as usize] = Some(make_hand_geometry_sample(&captured));
                geometry[side as usize] = Some(captured);
            }
            "geometry.sample" => {
                let side = side_of(&s);
                let sample = samples[side].as_mut().unwrap();
                sample_hand_geometry(
                    geometry[side].as_ref().unwrap(),
                    &s.spec("spec"),
                    &s.spec("spread"),
                    sample,
                );
                let points: Vec<Vec3> = sample.points.iter().map(|q| q.position).collect();
                s.same_vecs(&points);
            }
            "contact.capture" => {
                let palm = s.opt_vec3("palm").unwrap();
                let captured =
                    capture_hand_contact_geometry(geometry[side_of(&s)].as_ref().unwrap(), &palm);
                s.same_hash(contact_digest(&captured), "digest");
                contacts[s.index("slot")] = Some(captured);
            }
            "contact.sample" => {
                let surface = s.flag("selector.surface.present").then(|| {
                    [
                        ContactSurface::Center,
                        ContactSurface::Pad,
                        ContactSurface::Back,
                    ][s.index("selector.surface")]
                });
                let selector = if s.index("selector.kind") == 0 {
                    HandContact::Palm {
                        region: [PalmRegion::Heel, PalmRegion::Center][s.index("selector.region")],
                        surface,
                    }
                } else {
                    HandContact::Finger {
                        finger: Finger::ALL[s.index("selector.finger")],
                        segment: s.index("selector.segment") as u8,
                        fraction: s.scalar("selector.fraction"),
                        surface,
                    }
                };
                let mut out = s.vec3("outVec");
                let ok = sample_hand_contact(
                    contacts[s.index("slot")].as_ref().unwrap(),
                    &s.spec("spec"),
                    &s.spec("spread"),
                    &selector,
                    s.scalar("clearance"),
                    &mut out,
                );
                s.same_bool(ok, "ok");
                s.same(&[out.x, out.y, out.z], "outVec");
            }
            "clearance.build" => {
                let mut built = ArmAnatomy::new(&p, &mut g);
                s.same_bool(built.update(&mut g), "ok");
                let clearance =
                    FingerClearance::new(&p, hands.as_ref().unwrap(), &built, clearance_of);
                s.same(&[clearance.turn_max], "value");
                anat = Some(built);
                fingers = Some(clearance);
            }
            "clearance.note" => {
                let side = s.side();
                let clearance = fingers.as_mut().unwrap();
                clearance.note_fingers(&p, &mut g, side);
                s.same_vecs(clearance.finger_shape(side));
                s.same_nums(&clearance.finger_frame(side).elements);
            }
            "clearance.curl" => {
                let side = s.side();
                let rig = FingerRig {
                    p: &p,
                    joints: &joints,
                    hands: hands.as_ref().unwrap(),
                    rest_of: &rest_q,
                };
                let posed = fingers.as_mut().unwrap().curl_clear_of_face(
                    &rig,
                    &mut g,
                    anat.as_mut().unwrap(),
                    side,
                    &s.spec("spec"),
                    &s.spec("spread"),
                );
                let posed: Vec<f64> = posed.iter().map(|v| v.unwrap()).collect();
                s.same_nums(&posed);
                let mut touched = vec![
                    p.bones[crate::profile::BoneSlot::arm(crate::profile::ArmSlot::Hand, side)
                        as usize],
                ];
                touched.extend(finger_bones(&p, side));
                s.same_touched(&g, &touched);
            }
            "arm.calibrate" => {
                let joints = arm_joints(s.index("joints"));
                let input = ArmCalibrationInput {
                    upper: UpperCalibrationInput {
                        axis: s.vec3("calibration.upper.axis"),
                        rest: s.quat("calibration.upper.rest"),
                        front: s.vec3("calibration.upper.front"),
                    },
                    lower: BoneCalibrationInput {
                        axis: s.vec3("calibration.lower.axis"),
                        rest: s.quat("calibration.lower.rest"),
                    },
                    hand: HandCalibrationInput {
                        axis: s.vec3("calibration.hand.axis"),
                        rest: s.quat("calibration.hand.rest"),
                        palm: s.vec3("calibration.hand.palm"),
                    },
                    radial_sign: s.scalar("calibration.radialSign"),
                    joints: &joints,
                };
                let refusal = match capture_arm_calibration(&input) {
                    Ok(c) => {
                        s.same_hash(calibration_digest(&c), "digest");
                        calibrations[s.index("slot")] = Some(c);
                        -1.0
                    }
                    Err(e) => e as usize as f64,
                };
                s.same_bool(refusal < 0.0, "ok");
                s.same(&[refusal], "refusal");
            }
            "arm.forward" => {
                let mut r = ArmForwardResult::default();
                forward_arm(
                    &s.configuration("configuration"),
                    calibrations[s.index("slot")].as_ref().unwrap(),
                    &s.context(),
                    &mut r,
                );
                s.same_vecs(&[r.u, r.l, r.h, r.palm, r.elbow, r.wrist]);
                s.same_quats(&[
                    r.upper_world,
                    r.lower_world,
                    r.hand_world,
                    r.upper_local,
                    r.lower_local,
                    r.hand_local,
                ]);
            }
            "arm.bound" => {
                let mut out = ArmConfiguration::default();
                bound_arm_configuration(
                    &s.configuration("configuration"),
                    calibrations[s.index("slot")].as_ref().unwrap(),
                    &mut out,
                );
                s.same_nums(&configuration_values(&out));
            }
            "arm.inverse" => {
                let mut out = s.configuration("outConf");
                let previous = s
                    .flag("previous.present")
                    .then(|| s.configuration("previous"));
                let palm = s.opt_vec3("palm");
                let ok = configuration_of_directions(
                    &ArmDirections {
                        upper_arm: s.vec3("directions.upperArm"),
                        lower_arm: s.vec3("directions.lowerArm"),
                        hand: s.vec3("directions.hand"),
                    },
                    palm.as_ref(),
                    calibrations[s.index("slot")].as_ref().unwrap(),
                    &s.context(),
                    previous.as_ref(),
                    &mut out,
                );
                s.same_bool(ok, "ok");
                s.same_nums(&configuration_values(&out));
            }
            "hand.frame" => {
                let mut point = s.vec3("point");
                let mut m = Mat3::default();
                let ok = hand_frame(&mut point, &s.opt_vec3("palm").unwrap(), &mut m).is_some();
                s.same_bool(ok, "ok");
                s.same_vecs(&[point]);
                s.same_nums(&m.elements);
            }
            other => panic!("unknown step {other}"),
        }
        s.same_hash(graph_hash(&g), "hash");
    }
    assert_eq!(seen, [1, 1, 4, 5, 2, 2, 5, 3, 11, 1, 6, 4, 7, 7, 2, 11, 3]);
}

fn side_of(s: &Step) -> usize {
    s.index("side")
}
