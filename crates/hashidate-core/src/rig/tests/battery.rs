use super::*;
use crate::anatomy::strain::StrainZone;
use crate::corpus_replay::Corpus;
use crate::profile::base;
use crate::rig::arm_driver::DriverOutput;
use crate::rig::arm_path::plan::{ArmPathPlanOutput, ArmPathRequest};
use crate::rig::hand_geometry::{ContactSurface, PalmRegion};
use crate::rig::testkit::{
    Stream, configuration_of, configuration_values, context_of, context_values, forward_values,
    graph_hash, halves, hash_halves,
};
use crate::scene::graph::flag;

/// The record tags; the last three are the motion battery's, which [`replay`] hands on.
const TAGS: [&str; 12] = [
    "begin", "new", "rig", "anat", "face", "driver", "dt", "frame", "end", "txNew", "tx", "axes",
];
const METHODS: [&str; 38] = [
    "acceptedArmState",
    "bootstrapStandingPose",
    "armStateForBodyInitialization",
    "armDriver",
    "predictHandContact",
    "beginBodyArmFrame",
    "finishLegacyBodyFrame",
    "armForwardContext",
    "armForwardContextFromUpdatedBody",
    "captureProposedBodyContext",
    "applyBodyContext",
    "stageArmForward",
    "commitArmFrame",
    "commitArmTransport",
    "lastAcceptedHandPose",
    "reset",
    "addOffset",
    "commitSpine",
    "readHeadOffset",
    "commitEyes",
    "plantLegs",
    "girdleRoom",
    "turnGirdle",
    "aimShoulder",
    "aimArm",
    "aimArmLegacy",
    "measure",
    "solveReachNatural",
    "solvePoint",
    "solveReach",
    "curlFinger",
    "curlHand",
    "curlFingerLegacy",
    "curlHandLegacy",
    "fingerClearance",
    "fingerShape",
    "fingerFrame",
    "limitsEnabled",
];
/// The calls that neither read nor write the tree, recorded without a diff or a state.
const READS: [&str; 8] = [
    "acceptedArmState",
    "armDriver",
    "lastAcceptedHandPose",
    "addOffset",
    "fingerClearance",
    "fingerShape",
    "fingerFrame",
    "turnGirdle",
];
const DRIVER_METHODS: [&str; 9] = [
    "captureVolumeFrame",
    "composeRequest",
    "configurationFromPose",
    "fillBounds",
    "planFrom",
    "restoreEndpointFrom",
    "validateLockedPose",
    "requestForConfiguration",
    "refreshAcceptedForward",
];
/// A node's state as the recording dumps it.
const NODE: usize = 43;

fn files(name: &str) -> Vec<String> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpora");
    ('a'..='z')
        .map(|c| format!("{name}-{c}"))
        .take_while(|name| dir.join(format!("{name}.json")).exists())
        .collect()
}

pub(crate) fn spec(s: &mut Stream) -> FingerSpec {
    let mask = s.index();
    std::array::from_fn(|i| (mask & (1 << i) != 0).then(|| s.f64()))
}

fn put_spec(out: &mut Vec<f64>, spec: &FingerSpec) {
    let mask = spec
        .iter()
        .enumerate()
        .filter(|(_, v)| v.is_some())
        .fold(0, |m, (i, _)| m | (1 << i));
    out.push(f64::from(mask));
    out.extend(spec.iter().flatten());
}

fn put_opt_vec(out: &mut Vec<f64>, v: Option<&Vec3>) {
    match v {
        Some(v) => out.extend([1.0, v.x, v.y, v.z]),
        None => out.push(0.0),
    }
}

pub(crate) fn put_vec(out: &mut Vec<f64>, v: &Vec3) {
    out.extend([v.x, v.y, v.z]);
}

fn forward_of(s: &mut Stream) -> ArmForwardResult {
    ArmForwardResult {
        u: s.vec3(),
        l: s.vec3(),
        h: s.vec3(),
        palm: s.vec3(),
        elbow: s.vec3(),
        wrist: s.vec3(),
        upper_world: s.quat(),
        lower_world: s.quat(),
        hand_world: s.quat(),
        upper_local: s.quat(),
        lower_local: s.quat(),
        hand_local: s.quat(),
    }
}

fn solution_of(s: &mut Stream) -> ArmSolution {
    ArmSolution {
        links: ReachLinks {
            upper_arm: s.vec3(),
            lower_arm: s.vec3(),
        },
        hand: s.vec3(),
        palm: s.vec3(),
        tip: s.vec3(),
        twist: s.f64(),
        strain: s.flag().then(|| s.f64()),
        swivel_dir: s.vec3(),
        clasp: s.flag().then(|| s.flag()),
    }
}

fn put_solution(out: &mut Vec<f64>, o: &ArmSolution) {
    for v in [o.links.upper_arm, o.links.lower_arm, o.hand, o.palm, o.tip] {
        put_vec(out, &v);
    }
    out.push(o.twist);
    match o.strain {
        Some(v) => out.extend([1.0, v]),
        None => out.push(0.0),
    }
    put_vec(out, &o.swivel_dir);
    match o.clasp {
        Some(v) => out.extend([1.0, f64::from(u8::from(v))]),
        None => out.push(0.0),
    }
}

fn put_arm_state(out: &mut Vec<f64>, s: &AcceptedArmState) {
    for d in &s.directions {
        out.extend(d);
    }
    out.extend(s.palm);
    out.extend(s.curls);
    out.extend(s.spread);
    out.push(s.forearm_roll);
}

fn put_sense(out: &mut Vec<f64>, pose: Option<&HandSensePose>) {
    match pose {
        Some(p) => {
            out.push(1.0);
            for v in [p.knuckle, p.palm, p.forearm, p.index, p.little] {
                put_vec(out, &v);
            }
        }
        None => out.push(0.0),
    }
}

fn put_request(out: &mut Vec<f64>, r: &ArmPathRequest) {
    put_vec(out, &r.wrist);
    put_vec(out, &r.hand);
    put_opt_vec(out, r.palm.as_ref());
    put_spec(out, &r.curls);
    put_spec(out, &r.spread);
    put_opt_vec(out, r.elbow.as_ref());
}

fn put_plan(out: &mut Vec<f64>, o: &ArmPathPlanOutput) {
    out.extend(o.q);
    out.extend(configuration_values(&o.configuration));
    out.extend(forward_values(&o.forward));
    out.push(o.status as usize as f64);
    out.extend([
        o.position_error,
        o.orientation_error,
        o.secondary_error,
        o.max_violation,
        o.iterations as f64,
        o.environment_batches as f64,
        o.points.len() as f64,
    ]);
    for p in &o.points {
        put_vec(out, &p.position);
    }
    out.push(o.clearances.len() as f64);
    for r in &o.clearances {
        out.extend([
            r.point_index.map_or(-1.0, |p| p as f64),
            f64::from(u8::from(r.valid)),
            r.distance,
            r.normal.x,
            r.normal.y,
            r.normal.z,
        ]);
    }
}

/// `rigStateValues`: what the rig keeps that a caller can see or a later call reads.
pub(crate) fn state_values(rig: &Rig) -> Vec<f64> {
    let b = |v: bool| f64::from(u8::from(v));
    let mut v = vec![
        b(rig.limits_enabled),
        b(rig.arm_continuation_ready),
        rig.external_arm_revision as f64,
        rig.accepted_rise,
        rig.accepted_turn,
        b(rig.last_plant_success),
        b(rig.standing_bootstrap_claimed),
        rig.dt,
        rig.fore_roll[0],
        rig.fore_roll[1],
        rig.upper_roll[0],
        rig.upper_roll[1],
    ];
    for x in [rig.anat.up(), rig.anat.right(), rig.anat.fwd()] {
        put_vec(&mut v, x);
    }
    for side in Side::BOTH {
        let s = side as usize;
        put_arm_state(&mut v, &rig.accepted_arm_state[s]);
        v.extend(rig.posed_curls[s]);
        v.extend(rig.posed_spread[s]);
        put_sense(&mut v, rig.last_accepted_hand_pose(side));
        let Some(d) = rig.arm_drivers[s].as_ref() else {
            v.push(0.0);
            continue;
        };
        v.push(1.0);
        v.extend(d.accepted_q);
        v.extend(configuration_values(&d.accepted_configuration));
        v.extend(d.accepted_curls);
        v.extend(d.accepted_spread);
        v.push(d.request_roll_history());
        v.extend(forward_values(&d.accepted_forward));
        v.extend(d.output.q);
        v.extend(d.bridge_output.q);
        v.extend(d.target_q);
    }
    for pose in [&rig.accepted_body_pose, &rig.proposed_body_pose] {
        for q in &pose.slots {
            match q {
                Some(q) => v.extend([1.0, q.x, q.y, q.z, q.w]),
                None => v.push(0.0),
            }
        }
        put_vec(&mut v, &pose.hips_position);
        v.extend([pose.rise, pose.turn]);
    }
    put_vec(&mut v, &rig.plant.pre_plant_hips);
    put_vec(&mut v, &rig.plant.post_plant_hips);
    for q in [rig.plant.pre_turn_hips_q, rig.plant.post_turn_hips_q] {
        v.extend([q.x, q.y, q.z, q.w]);
    }
    v
}

/// Write one node's recorded parts: TRS, matrix, matrixWorld, the flag, by `mask`.
pub(crate) fn write_parts(g: &mut Graph, i: usize, mask: usize, s: &mut Stream) {
    if mask & 1 != 0 {
        g.position[3 * i..3 * i + 3].copy_from_slice(s.take(3));
        g.quaternion[4 * i..4 * i + 4].copy_from_slice(s.take(4));
        g.scale[3 * i..3 * i + 3].copy_from_slice(s.take(3));
    }
    if mask & 2 != 0 {
        g.matrix[16 * i..16 * i + 16].copy_from_slice(s.take(16));
    }
    if mask & 4 != 0 {
        g.matrix_world[16 * i..16 * i + 16].copy_from_slice(s.take(16));
    }
    if mask & 8 != 0 {
        if s.flag() {
            g.flags[i] |= flag::MATRIX_WORLD_NEEDS_UPDATE;
        } else {
            g.flags[i] &= !flag::MATRIX_WORLD_NEEDS_UPDATE;
        }
    }
}

/// What the other layers changed since the last record.
pub(crate) fn apply_diff(g: &mut Graph, s: &mut Stream) {
    for _ in 0..s.index() {
        let i = s.index();
        let mask = s.index();
        write_parts(g, i, mask, s);
    }
}

/// The last context each side's driver calls carried.
struct Contexts([Option<ArmForwardContext>; 2]);

impl Contexts {
    fn read(&mut self, s: &mut Stream, side: Side) -> ArmForwardContext {
        if s.flag() {
            self.0[side as usize] = Some(context_of(s));
        }
        self.0[side as usize].expect("a context before its repeat")
    }
}

fn arm(s: &mut Stream) -> [Option<Vec3>; 4] {
    std::array::from_fn(|_| s.opt_vec3())
}

fn contact(s: &mut Stream) -> HandContact {
    let surface = |s: &mut Stream| {
        s.flag().then(|| {
            [
                ContactSurface::Center,
                ContactSurface::Pad,
                ContactSurface::Back,
            ][s.index()]
        })
    };
    if s.index() == 0 {
        let region = [PalmRegion::Heel, PalmRegion::Center][s.index()];
        HandContact::Palm {
            region,
            surface: surface(s),
        }
    } else {
        let finger = Finger::ALL[s.index()];
        let segment = s.f64() as u8;
        let fraction = s.f64();
        HandContact::Finger {
            finger,
            segment,
            fraction,
            surface: surface(s),
        }
    }
}

/// A plan output's `q` and `forward` as a commit is handed them.
fn plan_reference(rig: &Rig, s: &mut Stream, side: Side) -> ([f64; 7], ArmForwardResult) {
    let driver = rig.arm_drivers[side as usize].as_ref();
    match s.index() {
        0 => {
            let o = &driver.expect("a driver").output;
            (o.q, o.forward)
        }
        1 => {
            let o = &driver.expect("a driver").bridge_output;
            (o.q, o.forward)
        }
        4 => (s.q(), forward_of(s)),
        k => panic!("{}: plan reference {k}", s.what),
    }
}

fn forward_reference(rig: &Rig, s: &mut Stream, side: Side) -> ArmForwardResult {
    let driver = rig.arm_drivers[side as usize].as_ref();
    match s.index() {
        0 => driver.expect("a driver").output.forward,
        1 => driver.expect("a driver").bridge_output.forward,
        2 => driver.expect("a driver").accepted_forward,
        4 => forward_of(s),
        k => panic!("{}: forward reference {k}", s.what),
    }
}

fn context_reference(rig: &Rig, s: &mut Stream, side: Side) -> ArmForwardContext {
    match s.index() {
        3 => rig.arm_contexts[side as usize],
        4 => context_of(s),
        k => panic!("{}: context reference {k}", s.what),
    }
}

/// Replay one `Rig` call; its output values as the recording hashes them.
fn rig_call(rig: &mut Rig, g: &mut Graph, method: &str, s: &mut Stream) -> Vec<f64> {
    let mut out = Vec::new();
    let b = |v: bool| f64::from(u8::from(v));
    match method {
        "acceptedArmState" => {
            let side = s.side();
            put_arm_state(&mut out, rig.accepted_arm_state(side));
        }
        "bootstrapStandingPose" => {
            let poses = [(); 2].map(|_| {
                let [shoulder, upper_arm, lower_arm, hand, palm] = [(); 5].map(|_| s.vec3());
                let curls = spec(s);
                let spread = spec(s);
                StandingArmPose {
                    shoulder,
                    upper_arm,
                    lower_arm,
                    hand,
                    palm,
                    curls,
                    spread,
                }
            });
            out.push(b(rig.bootstrap_standing_pose(g, &poses)));
        }
        "armStateForBodyInitialization" => {
            let side = s.side();
            let state = *rig.arm_state_for_body_initialization(g, side);
            put_arm_state(&mut out, &state);
        }
        "armDriver" => match rig.arm_driver(s.side()) {
            Some(d) => {
                out.push(1.0);
                out.extend(d.accepted_q);
            }
            None => out.push(0.0),
        },
        "predictHandContact" => {
            let side = s.side();
            let selector = contact(s);
            let curls = spec(s);
            let spread = spec(s);
            match rig.predict_hand_contact(g, side, &selector, &curls, &spread) {
                Some(p) => {
                    out.push(1.0);
                    put_vec(&mut out, &p.contact);
                    out.push(p.sample.points.len() as f64);
                    for point in &p.sample.points {
                        put_vec(&mut out, &point.position);
                    }
                    out.extend(p.bind_frame.elements);
                }
                None => out.push(0.0),
            }
        }
        "beginBodyArmFrame" => out.push(b(rig.begin_body_arm_frame(g))),
        "finishLegacyBodyFrame" => {
            let (rise, turn) = (s.f64(), s.f64());
            rig.finish_legacy_body_frame(g, rise, turn);
        }
        "armForwardContext" | "armForwardContextFromUpdatedBody" => {
            let side = s.side();
            let context = if method == "armForwardContext" {
                rig.arm_forward_context(g, side)
            } else {
                rig.arm_forward_context_from_updated_body(g, side)
            };
            match context {
                Some(c) => {
                    out.push(1.0);
                    out.extend(context_values(c));
                }
                None => out.push(0.0),
            }
        }
        "captureProposedBodyContext" => {
            let (rise, turn) = (s.f64(), s.f64());
            rig.capture_proposed_body_context(g, rise, turn);
        }
        "applyBodyContext" => {
            let (alpha, transport, after) = (s.f64(), s.f64(), s.flag());
            out.push(rig.apply_body_context(g, alpha, transport, after));
        }
        "stageArmForward" => {
            let side = s.side();
            let forward = forward_reference(rig, s, side);
            let curls = spec(s);
            let spread = spec(s);
            out.push(b(rig.stage_arm_forward(g, side, &forward, &curls, &spread)));
        }
        "commitArmFrame" => {
            let plans = Side::BOTH.map(|side| {
                let (q, forward) = plan_reference(rig, s, side);
                let context = context_reference(rig, s, side);
                let curls = spec(s);
                let spread = spec(s);
                ArmFrameSideCommit {
                    q,
                    forward,
                    context,
                    curls,
                    spread,
                }
            });
            let (rise, turn, after) = (s.f64(), s.f64(), s.flag());
            out.push(b(rig.commit_arm_frame(g, &plans, rise, turn, after)));
        }
        "commitArmTransport" => {
            let (lift, turn, after) = (s.f64(), s.f64(), s.flag());
            out.push(b(rig.commit_arm_transport(g, lift, turn, after)));
        }
        "lastAcceptedHandPose" => {
            let side = s.side();
            put_sense(&mut out, rig.last_accepted_hand_pose(side));
        }
        "reset" => rig.reset(g),
        "addOffset" => {
            let slot = OffsetSlot::ALL[s.index()];
            let [x, y, z] = [s.f64(), s.f64(), s.f64()];
            rig.add_offset(slot, x, y, z);
        }
        "commitSpine" => rig.commit_spine(g),
        "readHeadOffset" => {
            let mut q = Quat::default();
            let ok = rig.read_head_offset(g, &mut q);
            out.push(b(ok));
            if ok {
                out.extend([q.x, q.y, q.z, q.w]);
            }
        }
        "commitEyes" => rig.commit_eyes(g),
        "plantLegs" => {
            let (rise, turn, after) = (s.f64(), s.f64(), s.flag());
            rig.plant_legs(g, rise, turn, after);
        }
        "girdleRoom" => {
            let side = s.side();
            let target = s.vec3();
            let d = s.vec3();
            let weight = s.f64();
            let mut turn = s.vec3();
            rig.girdle_room(g, side, &target, &[d.x, d.y, d.z], weight, &mut turn);
            put_vec(&mut out, &turn);
        }
        "turnGirdle" => {
            let d = s.vec3();
            let turn = s.vec3();
            let mut dir = [d.x, d.y, d.z];
            rig.turn_girdle(&mut dir, &turn);
            out.extend(dir);
        }
        "aimShoulder" => {
            let side = s.side();
            let dir = s.opt_vec3();
            rig.aim_shoulder(g, side, dir.as_ref());
        }
        "aimArm" | "aimArmLegacy" => {
            let side = s.side();
            let dirs = arm(s);
            let twist = s.f64();
            let palm = s.opt_vec3();
            let weight = s.f64();
            if method == "aimArm" {
                out.push(b(rig.aim_arm(g, side, &dirs, twist, palm.as_ref(), weight)));
            } else {
                rig.aim_arm_legacy(g, side, &dirs, twist, palm.as_ref(), weight);
            }
        }
        "measure" => match rig.measure(g, s.side()) {
            Some(rows) => {
                out.extend([1.0, rows.len() as f64]);
                for row in &rows {
                    let zone = match row.zone {
                        StrainZone::Natural => 0.0,
                        StrainZone::Strained => 1.0,
                        StrainZone::Limit => 2.0,
                    };
                    out.extend([
                        row.deg,
                        row.strain,
                        zone,
                        row.range[0],
                        row.range[1],
                        b(row.measured),
                    ]);
                }
            }
            None => out.push(0.0),
        },
        "solveReachNatural" => {
            let side = s.side();
            let target = s.vec3();
            let hand_dir = s.opt_vec3();
            let mut solution = solution_of(s);
            let pole = s.opt_vec3();
            let ok = rig.solve_reach_natural(
                g,
                side,
                &target,
                hand_dir.as_ref(),
                &mut solution,
                pole.as_ref(),
            );
            out.push(b(ok));
            put_solution(&mut out, &solution);
        }
        "solvePoint" => {
            let side = s.side();
            let request = PointRequest {
                azimuth: s.flag().then(|| s.f64()),
                elevation: s.flag().then(|| s.f64()),
                extent: s.flag().then(|| s.f64()),
                finger: s.flag().then(|| Finger::ALL[s.index()]),
                point: s.opt_vec3(),
                palm: s.opt_vec3(),
            };
            let mut solution = solution_of(s);
            out.push(b(rig.solve_point(g, side, &request, &mut solution)));
            put_solution(&mut out, &solution);
        }
        "solveReach" => {
            let side = s.side();
            let target = s.vec3();
            let angle = s.f64();
            let mut links = ReachLinks {
                upper_arm: s.vec3(),
                lower_arm: s.vec3(),
            };
            let framed = s.flag().then(|| s.flag());
            out.push(b(
                rig.solve_reach(g, side, &target, angle, &mut links, framed)
            ));
            put_vec(&mut out, &links.upper_arm);
            put_vec(&mut out, &links.lower_arm);
        }
        "curlFinger" | "curlFingerLegacy" => {
            let finger = Finger::ALL[s.index()];
            let side = s.side();
            let amount = s.f64();
            if method == "curlFinger" {
                out.push(b(rig.curl_finger(g, finger, side, amount)));
            } else {
                rig.curl_finger_legacy(g, finger, side, amount);
            }
        }
        "curlHand" | "curlHandLegacy" => {
            let side = s.side();
            let curls = spec(s);
            let spread = spec(s);
            if method == "curlHand" {
                out.push(b(rig.curl_hand(g, side, &curls, &spread)));
            } else {
                rig.curl_hand_legacy(g, side, &curls, &spread);
            }
        }
        "fingerClearance" => out.push(rig.finger_clearance(s.side())),
        "fingerShape" => {
            let shape = rig.finger_shape(s.side());
            out.push(shape.len() as f64);
            for v in shape {
                put_vec(&mut out, v);
            }
        }
        "fingerFrame" => out.extend(rig.finger_frame(s.side()).elements),
        "limitsEnabled" => {
            let on = s.flag();
            out.push(b(rig.set_limits_enabled(g, on).is_err()));
        }
        other => panic!("{}: no replay for {other}", s.what),
    }
    out
}

/// Replay one call the arm transaction made on a driver.
fn driver_call(
    rig: &mut Rig,
    g: &mut Graph,
    method: &str,
    side: Side,
    contexts: &mut Contexts,
    s: &mut Stream,
) -> Vec<f64> {
    let mut out = Vec::new();
    let b = |v: bool| f64::from(u8::from(v));
    let (driver, anat) = rig.arm_driver_mut(side).expect("a driver");
    match method {
        "captureVolumeFrame" => driver.capture_volume_frame(g, anat),
        "composeRequest" => {
            let context = contexts.read(s, side);
            let [u, l, h] = [s.vec3(), s.vec3(), s.vec3()];
            let palm = s.opt_vec3();
            let (weight, twist) = (s.f64(), s.f64());
            let curls = spec(s);
            let spread = spec(s);
            let advance = s.flag();
            let request = driver.compose_request(
                &context,
                &u,
                &l,
                &h,
                palm.as_ref(),
                weight,
                twist,
                &curls,
                &spread,
                advance,
            );
            put_request(&mut out, request);
            out.push(driver.request_roll_history());
        }
        "configurationFromPose" => {
            let context = contexts.read(s, side);
            let [u, l, h] = [s.vec3(), s.vec3(), s.vec3()];
            let palm = s.opt_vec3();
            out.push(b(driver.configuration_from_pose(
                &context,
                &u,
                &l,
                &h,
                palm.as_ref(),
            )));
            out.extend(driver.target_q);
            out.extend(configuration_values(&driver.target_configuration));
        }
        "fillBounds" => {
            let q = s.q();
            let (dt, temporal) = (s.f64(), s.flag());
            let bounds = driver.fill_bounds(&q, dt, temporal);
            out.extend(bounds.lower);
            out.extend(bounds.upper);
        }
        "planFrom" => {
            let q = s.q();
            let context = contexts.read(s, side);
            let (dt, temporal) = (s.f64(), s.flag());
            let plan = driver.plan_from(anat, &q, &context, dt, temporal);
            put_plan(&mut out, plan);
        }
        "restoreEndpointFrom" => {
            let q = s.q();
            let context = contexts.read(s, side);
            let (dt, temporal) = (s.f64(), s.flag());
            out.push(b(
                driver.restore_endpoint_from(anat, &q, &context, dt, temporal)
            ));
            put_plan(&mut out, &driver.output);
        }
        "validateLockedPose" => {
            let q = s.q();
            let context = contexts.read(s, side);
            let curls = spec(s);
            let spread = spec(s);
            let which = if s.index() == 0 {
                DriverOutput::Output
            } else {
                DriverOutput::Bridge
            };
            let ok = driver.validate_locked_pose(anat, &q, &context, &curls, &spread, which);
            out.push(b(ok));
            put_plan(
                &mut out,
                match which {
                    DriverOutput::Output => &driver.output,
                    DriverOutput::Bridge => &driver.bridge_output,
                },
            );
        }
        "requestForConfiguration" => {
            let configuration = configuration_of(s.take(7));
            let context = contexts.read(s, side);
            let curls = spec(s);
            let spread = spec(s);
            let request =
                driver.request_for_configuration(&configuration, &context, &curls, &spread);
            put_request(&mut out, request);
            out.push(driver.request_roll_history());
        }
        "refreshAcceptedForward" => {
            let context = contexts.read(s, side);
            out.extend(forward_values(driver.refresh_accepted_forward(&context)));
        }
        other => panic!("{}: no replay for {other}", s.what),
    }
    out
}

/// A heavy record's close: the output when there is one, the rig's state and the tree.
pub(crate) fn same_close(s: &mut Stream, rig: &Rig, g: &Graph, out: &[f64]) {
    if !out.is_empty() {
        s.same(&hash_halves(out), "output");
    }
    s.same(&hash_halves(&state_values(rig)), "state");
    s.same(&halves(graph_hash(g)), "tree");
}

/// A call the rig battery's loop does not replay itself: the tag, the tree, the rig and
/// the stream at the record's body.
pub(crate) type Extra<'e> = dyn FnMut(&str, &mut Graph, &mut Rig, &mut Stream) + 'e;

pub(crate) struct ReplayResult {
    pub seen: std::collections::BTreeMap<String, usize>,
    pub fixtures: usize,
    pub files: usize,
    pub changes: Vec<crate::rig::testkit::ExpectedChange>,
}

/// Replay the call battery `name`, handing the motion tags to `extra`. Returns how often
/// each tag and method was replayed, and the fixtures that ended.
pub(crate) fn replay(name: &str, extra: &mut Extra) -> ReplayResult {
    replay_inner(name, extra, false)
}

/// Replay against the original immutable input stream and collect only changed hash pairs.
pub(crate) fn replay_recording(name: &str, extra: &mut Extra) -> ReplayResult {
    replay_inner(name, extra, true)
}

fn replay_inner(name: &str, extra: &mut Extra, recording: bool) -> ReplayResult {
    let files = files(name);
    assert!(!files.is_empty(), "no {name} files");
    let mut begin: Vec<f64> = Vec::new();
    let mut built: Option<(Graph, Profile)> = None;
    let mut live: Option<(Graph, Rig)> = None;
    let mut contexts = Contexts([None, None]);
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    let mut changes = Vec::new();
    let mut fixtures = 0;
    let mut n = 0;
    for file in &files {
        let corpus = Corpus::load(file);
        let values = corpus.case(0).output("stream");
        let mut s = if recording {
            Stream::recording(values, file)
        } else {
            Stream::new(values)
        };
        while !s.done() {
            let tag = TAGS[s.index()];
            s.what = format!("{file} #{n} {tag}");
            n += 1;
            *seen.entry(tag.to_owned()).or_default() += 1;
            match tag {
                "begin" => {
                    assert!(live.is_none(), "{}: a fixture left open", s.what);
                    let nodes = s.index();
                    if s.flag() {
                        begin = s.take(nodes * NODE).to_vec();
                    }
                    let (mut g, p) = base::avatar();
                    assert_eq!(g.len(), nodes, "{}", s.what);
                    let mut dump = Stream::new(&begin);
                    for i in 0..nodes {
                        write_parts(&mut g, i, 15, &mut dump);
                    }
                    built = Some((g, p));
                    contexts = Contexts([None, None]);
                }
                "new" => {
                    let (mut g, p) = built.take().expect("a begin before new");
                    let rig = Rig::new(p, &mut g);
                    let mut off = vec![rig.arm_solver_off.len() as f64];
                    off.extend(rig.arm_solver_off.iter().map(|o| o.side as usize as f64));
                    s.same(&hash_halves(&off), "armSolverOff");
                    s.same(&halves(graph_hash(&g)), "tree");
                    s.same(&hash_halves(&state_values(&rig)), "state");
                    live = Some((g, rig));
                }
                "dt" => live.as_mut().expect("a rig").1.dt = s.f64(),
                "rig" => {
                    let (g, rig) = live.as_mut().expect("a rig");
                    let method = METHODS[s.index()];
                    s.what = format!("{file} #{} rig.{method}", n - 1);
                    *seen.entry(method.to_owned()).or_default() += 1;
                    let heavy = !READS.contains(&method);
                    if heavy {
                        apply_diff(g, &mut s);
                    }
                    let out = rig_call(rig, g, method, &mut s);
                    if heavy {
                        same_close(&mut s, rig, g, &out);
                    } else if !out.is_empty() {
                        s.same(&hash_halves(&out), "output");
                    }
                }
                "anat" => {
                    let (g, rig) = live.as_mut().expect("a rig");
                    assert_eq!(s.index(), 0, "{}: anat.update", s.what);
                    apply_diff(g, &mut s);
                    let out = [f64::from(u8::from(rig.anat.update(g)))];
                    same_close(&mut s, rig, g, &out);
                }
                "face" => {
                    let (g, rig) = live.as_mut().expect("a rig");
                    assert_eq!(s.index(), 0, "{}: face.refresh", s.what);
                    apply_diff(g, &mut s);
                    rig.anat.face_mut().expect("a face").refresh(g);
                    same_close(&mut s, rig, g, &[]);
                }
                "driver" => {
                    let (g, rig) = live.as_mut().expect("a rig");
                    let method = DRIVER_METHODS[s.index()];
                    let side = s.side();
                    s.what = format!("{file} #{} driver.{method} {side:?}", n - 1);
                    *seen.entry(format!("driver.{method}")).or_default() += 1;
                    let heavy = method == "captureVolumeFrame";
                    if heavy {
                        apply_diff(g, &mut s);
                    }
                    let out = driver_call(rig, g, method, side, &mut contexts, &mut s);
                    if heavy {
                        same_close(&mut s, rig, g, &out);
                    } else {
                        s.same(&hash_halves(&out), "output");
                    }
                }
                "frame" => {
                    let (g, rig) = live.as_mut().expect("a rig");
                    for _ in 0..s.index() {
                        let i = s.index();
                        write_parts(g, i, 1, &mut s);
                    }
                    g.update_matrix_world(ROOT, true);
                    s.same(&hash_halves(&state_values(rig)), "state");
                    s.same(&halves(graph_hash(g)), "tree");
                }
                "end" => {
                    let (mut g, rig) = live.take().expect("a rig");
                    apply_diff(&mut g, &mut s);
                    same_close(&mut s, &rig, &g, &[rig.arm_solver_off.len() as f64]);
                    fixtures += 1;
                }
                other => {
                    let (g, rig) = live.as_mut().expect("a rig");
                    extra(other, g, rig, &mut s);
                }
            }
        }
        if recording {
            changes.extend(s.into_recorded_changes());
        }
    }
    assert!(live.is_none(), "the last fixture did not end");
    ReplayResult {
        seen,
        fixtures,
        files: files.len(),
        changes,
    }
}

fn assert_director_battery_coverage(
    seen: &std::collections::BTreeMap<String, usize>,
    fixtures: usize,
) {
    assert_eq!(fixtures, 4);
    for method in [
        "bootstrapStandingPose",
        "applyBodyContext",
        "commitArmFrame",
        "armForwardContextFromUpdatedBody",
        "stageArmForward",
        "plantLegs",
        "aimArm",
        "aimArmLegacy",
        "curlFinger",
        "curlHand",
        "curlHandLegacy",
        "measure",
        "solveReachNatural",
        "solvePoint",
        "predictHandContact",
        "finishLegacyBodyFrame",
        "limitsEnabled",
        "driver.planFrom",
        "face",
    ] {
        assert!(
            seen.get(method).is_some_and(|&c| c > 0),
            "{method} never replayed"
        );
    }
}

fn emit_recorded_expectations(battery: &str, result: ReplayResult) {
    for change in &result.changes {
        println!("HASHIDATE_EXPECTATIONS {}", change.json_line());
    }
    println!(
        "HASHIDATE_EXPECTATIONS {{\"type\":\"end\",\"battery\":\"{battery}\",\"files\":{},\"fixtures\":{},\"changes\":{}}}",
        result.files,
        result.fixtures,
        result.changes.len(),
    );
}

#[test]
fn replays_recorded_director_rig_calls_bit_for_bit() {
    let replay = replay("rig-battery", &mut |tag, _, _, s| {
        panic!("{}: no replay for {tag}", s.what)
    });
    assert_director_battery_coverage(&replay.seen, replay.fixtures);
}

#[test]
#[ignore = "run through tools/rust-core/record-battery-expectations.ts"]
fn record_current_rig_battery_expectations() {
    let replay = replay_recording("rig-battery", &mut |tag, _, _, s| {
        panic!("{}: no replay for {tag}", s.what)
    });
    assert_director_battery_coverage(&replay.seen, replay.fixtures);
    assert_eq!(replay.files, 8);
    emit_recorded_expectations("rig-battery", replay);
}
