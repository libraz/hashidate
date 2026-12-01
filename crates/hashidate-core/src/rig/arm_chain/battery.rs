use super::*;
use crate::anatomy::volumes::VolumePose;
use crate::corpus_replay::Corpus;
use crate::rig::arm_configuration::{ArmConfiguration, ArmForwardContext};
use crate::rig::arm_driver::{ArmDriver, ArmDriverAcceptedSnapshot, DriverOutput};
use crate::rig::arm_path::plan::{
    ArmPathClearance, ArmPathPlanOutput, ArmPathRequest, ArmPathStatus, configuration_from_q,
};
use crate::rig::arm_route::ArmRoute;
use crate::rig::testkit::{
    ChainPort, Driven, ExpectedChange, Stream, configuration_of, configuration_values,
    context_values, definition_values, forward_context, forward_values, graph_hash, halves,
    hash_halves, q4, v3,
};
use std::cell::RefCell;
use std::rc::Rc;

const FILES: [&str; 3] = ["rig-d-battery-a", "rig-d-battery-b", "rig-d-battery-c"];

const TAGS: [&str; 35] = [
    "setup",
    "context",
    "volume",
    "compose",
    "forConfig",
    "fromPose",
    "bound",
    "fillBounds",
    "plan",
    "restore",
    "validate",
    "accept",
    "refresh",
    "capture",
    "restoreState",
    "sample",
    "routeReset",
    "routeRetime",
    "routeTrack",
    "routeCommand",
    "routeLimit",
    "routeAbsorb",
    "routeStop",
    "routeTail",
    "routeAccept",
    "twistStage",
    "twistAccept",
    "twistReset",
    "aimShoulder",
    "aimArm",
    "releaseSlew",
    "releaseContinuity",
    "set",
    "update",
    "planHook",
];

/// The recorder's `planFrom` override: see `recordRigDBattery`.
#[derive(Clone, Copy)]
struct Hook {
    kind: usize,
    status: ArmPathStatus,
    error: f64,
    calls: usize,
}

const STATUSES: [ArmPathStatus; 4] = [
    ArmPathStatus::Progress,
    ArmPathStatus::Settled,
    ArmPathStatus::Stationary,
    ArmPathStatus::Blocked,
];

pub(super) fn rows_hash(rows: &[ArmPathClearance]) -> [f64; 2] {
    let flat: Vec<f64> = rows
        .iter()
        .flat_map(|r| {
            [
                r.key.map_or(-1.0, f64::from),
                r.point_index.map_or(-1.0, |p| p as f64),
                f64::from(u8::from(r.valid)),
                r.distance,
                r.normal.x,
                r.normal.y,
                r.normal.z,
            ]
        })
        .collect();
    hash_halves(&flat)
}

pub(super) fn same_request(s: &mut Stream, r: &ArmPathRequest) {
    s.same(&v3(&r.wrist), "request.wrist");
    s.same(&v3(&r.hand), "request.hand");
    s.same_opt_vec3(r.palm.as_ref(), "request.palm");
    s.same_opt_vec3(r.elbow.as_ref(), "request.elbow");
    s.same_spec(&r.curls, "request.curls");
    s.same_spec(&r.spread, "request.spread");
}

fn same_summary(s: &mut Stream, o: &ArmPathPlanOutput, statuses: &mut [usize; 4]) {
    s.same(&o.q, "q");
    s.same(
        &[
            o.status as usize as f64,
            o.position_error,
            o.orientation_error,
            o.secondary_error,
            o.max_violation,
            o.iterations as f64,
            o.environment_batches as f64,
        ],
        "status and errors",
    );
    s.same(&hash_halves(&forward_values(&o.forward)), "forward");
    let points: Vec<f64> = o.points.iter().flat_map(|p| v3(&p.position)).collect();
    s.same(&hash_halves(&points), "points");
    s.same(&rows_hash(&o.clearances), "rows");
    statuses[o.status as usize] += 1;
}

fn same_sampled(s: &mut Stream, driver: &ArmDriver, from: usize) {
    let taken: Vec<f64> = driver.environment.trace[from..]
        .iter()
        .flat_map(|[p, r]| {
            let (p, r) = (halves(*p), halves(*r));
            [p[0], p[1], r[0], r[1]]
        })
        .collect();
    s.same(&[(taken.len() / 4) as f64], "samples");
    s.same(&hash_halves(&taken), "sampled rows");
}

fn same_accepted(s: &mut Stream, d: &ArmDriver) {
    s.same(&d.accepted_q, "acceptedQ");
    s.same(
        &configuration_values(&d.accepted_configuration),
        "acceptedConfiguration",
    );
    s.same(&d.accepted_curls, "acceptedCurls");
    s.same(&d.accepted_spread, "acceptedSpread");
    s.same(
        &hash_halves(&forward_values(&d.accepted_forward)),
        "acceptedForward",
    );
    s.same(&[d.request_roll_history()], "rollHistory");
}

fn same_route(s: &mut Stream, r: &ArmRoute) {
    let mut flat = Vec::with_capacity(63);
    for a in [
        &r.goal_q,
        &r.q_acc,
        &r.v_acc,
        &r.a_acc,
        &r.tail0,
        &r.tail_v,
        &r.tail_a,
        &r.carry_from,
        &r.carry_rate,
    ] {
        flat.extend_from_slice(a);
    }
    s.same(&hash_halves(&flat), "route");
    s.same_flag(r.projected(), "projected");
    s.same_flag(r.solved(), "solved");
    s.same_flag(r.stopping(), "stopping");
}

fn same_touched(s: &mut Stream, h: &Driven, side: Side) {
    for slot in [
        ArmSlot::Shoulder,
        ArmSlot::UpperArm,
        ArmSlot::LowerArm,
        ArmSlot::Hand,
    ] {
        let b = h.profile.bone(BoneSlot::arm(slot, side)).unwrap();
        s.same(&q4(&h.graph.local_quaternion(b)), "arm bone");
    }
    for t in [side as usize, 2 + side as usize] {
        if let Some(binding) = h.profile.arm_twists[t] {
            s.same(&q4(&h.graph.local_quaternion(binding.helper)), "helper");
        }
    }
    s.same(
        &[h.fore_roll[side as usize], h.upper_roll[side as usize]],
        "rolls",
    );
}

fn same_volume(s: &mut Stream, d: &ArmDriver) {
    let frame = d.environment.volume_frame;
    for pose in [frame.torso, frame.head] {
        match pose {
            Some(VolumePose { o, up, right, fwd }) => {
                let mut v = vec![1.0];
                for x in [o, up, right, fwd] {
                    v.extend(v3(&x));
                }
                s.same(&v, "volume frame");
            }
            None => s.same(&[0.0], "volume frame"),
        }
    }
}

fn driver(h: &mut Driven, side: Side) -> (&mut ArmDriver, &mut ArmAnatomy) {
    h.driver(side)
}

#[test]
fn replays_the_ts_arm_driver_route_twists_and_chain_bit_for_bit() {
    replay_battery(false);
}

#[test]
#[ignore = "run through tools/rust-core/record-battery-expectations.ts"]
fn record_current_rig_d_battery_expectations() {
    let changes = replay_battery(true);
    for change in &changes {
        println!("HASHIDATE_EXPECTATIONS {}", change.json_line());
    }
    println!(
        "HASHIDATE_EXPECTATIONS {{\"type\":\"end\",\"battery\":\"rig-d-battery\",\"files\":{},\"fixtures\":1,\"changes\":{}}}",
        FILES.len(),
        changes.len(),
    );
}

/// Replay the battery; `recording` collects changed expectations instead of failing on them.
fn replay_battery(recording: bool) -> Vec<ExpectedChange> {
    let mut changes = Vec::new();
    let corpora: Vec<Corpus> = FILES.iter().map(|f| Corpus::load(f)).collect();
    let mut h = Driven::new();
    let mut contexts: [Option<ArmForwardContext>; 2] = [None, None];
    let mut routes = [ArmRoute::new(0.25), ArmRoute::new(0.25)];
    let mut snapshots = [ArmDriverAcceptedSnapshot::default(); 2];
    let mut seen = [0usize; 35];
    let hook = Rc::new(RefCell::new(Hook {
        kind: 0,
        status: ArmPathStatus::Progress,
        error: 0.0,
        calls: 0,
    }));
    for d in h.drivers.iter_mut().flatten() {
        let hook = hook.clone();
        d.plan_hook = Some(Box::new(move |_, start, out| {
            let mut k = hook.borrow_mut();
            match k.kind {
                1 => {
                    out.status = k.status;
                    out.q = *start;
                }
                2 => {
                    if k.calls == 0 {
                        out.status = ArmPathStatus::Blocked;
                        out.position_error = 0.05;
                        out.q = *start;
                    } else {
                        out.status = k.status;
                        out.position_error = k.error;
                    }
                    k.calls += 1;
                }
                3 => out.status = k.status,
                _ => {}
            }
        }));
    }
    let mut statuses = [0usize; 4];
    let mut n = 0;
    for (file, corpus) in FILES.iter().zip(&corpora) {
        let case = corpus.case(0);
        let mut s = if recording {
            Stream::recording_values(case.output("stream"), file)
        } else {
            Stream::new(case.output("stream"))
        };
        let mut records = 0;
        while !s.done() {
            let tag = s.index();
            s.what = format!("{file} record {records} (#{n} {})", TAGS[tag]);
            seen[tag] += 1;
            records += 1;
            n += 1;
            match TAGS[tag] {
                "setup" => {
                    s.same_flag(h.twists.is_some(), "twists");
                    for side in Side::BOTH {
                        s.same_opt_vec3(h.hands.palm_local()[side as usize].as_ref(), "palm");
                        s.same_opt_vec3(h.humeral_front[side as usize].as_ref(), "front");
                        s.same(
                            &[
                                h.anat.radial_sign[side as usize],
                                crate::rig::testkit::finger_clearance(&h.profile, side),
                            ],
                            "radial sign and finger clearance",
                        );
                    }
                    for side in Side::BOTH {
                        let present = h.drivers[side as usize].is_some();
                        s.same_flag(present, "driver");
                        if !present {
                            continue;
                        }
                        let d = h.drivers[side as usize].as_ref().unwrap();
                        s.same(
                            &hash_halves(&definition_values(&d.calibration, &d.hand_geometry)),
                            "definition",
                        );
                        s.same(
                            &[d.environment.row_count as f64, d.sweep_resolution],
                            "rows and resolution",
                        );
                        let context = h.seeded[side as usize].unwrap();
                        s.same(&context_values(&context), "context");
                        contexts[side as usize] = Some(context);
                        s.same_flag(true, "seeded");
                        s.same(&d.accepted_q, "acceptedQ");
                        s.same(&[d.request_roll_history()], "roll");
                    }
                }
                "context" => {
                    let side = s.side();
                    let c = forward_context(&h.profile, &mut h.graph, &mut h.anat, side);
                    s.same_flag(c.is_some(), "context ok");
                    if let Some(c) = c {
                        contexts[side as usize] = Some(c);
                    }
                    let c = contexts[side as usize].unwrap();
                    s.same(&context_values(&c), "context");
                }
                "volume" => {
                    let side = s.side();
                    h.capture_volume_frame(side);
                    same_volume(&mut s, h.drivers[side as usize].as_ref().unwrap());
                }
                "compose" => {
                    let side = s.side();
                    let (u, l, hd) = (s.vec3(), s.vec3(), s.vec3());
                    let palm = s.opt_vec3();
                    let (weight, twist) = (s.f64(), s.f64());
                    let (curls, spread) = (s.spec(), s.spec());
                    let advance = s.flag();
                    let c = contexts[side as usize].unwrap();
                    let (d, _) = driver(&mut h, side);
                    let r = *d.compose_request(
                        &c,
                        &u,
                        &l,
                        &hd,
                        palm.as_ref(),
                        weight,
                        twist,
                        &curls,
                        &spread,
                        advance,
                    );
                    same_request(&mut s, &r);
                    s.same(&[d.request_roll_history()], "rollHistory");
                }
                "forConfig" => {
                    let side = s.side();
                    let q = s.q();
                    let (curls, spread) = (s.spec(), s.spec());
                    let c = contexts[side as usize].unwrap();
                    let mut conf = ArmConfiguration::default();
                    configuration_from_q(&q, &mut conf);
                    let (d, _) = driver(&mut h, side);
                    let r = *d.request_for_configuration(&conf, &c, &curls, &spread);
                    same_request(&mut s, &r);
                }
                "fromPose" => {
                    let side = s.side();
                    let (u, l, hd) = (s.vec3(), s.vec3(), s.vec3());
                    let palm = s.opt_vec3();
                    let c = contexts[side as usize].unwrap();
                    let (d, _) = driver(&mut h, side);
                    let ok = d.configuration_from_pose(&c, &u, &l, &hd, palm.as_ref());
                    s.same_flag(ok, "ok");
                    s.same(
                        &configuration_values(&d.target_configuration),
                        "targetConfiguration",
                    );
                    s.same(&d.target_q, "targetQ");
                }
                "bound" => {
                    let side = s.side();
                    let wild = configuration_of(s.take(7));
                    let (d, _) = driver(&mut h, side);
                    let mut out = wild;
                    d.bound_configuration(&wild, &mut out);
                    s.same(&configuration_values(&out), "bounded");
                }
                "fillBounds" => {
                    let side = s.side();
                    let start = s.q();
                    let (dt, temporal) = (s.f64(), s.flag());
                    let (d, _) = driver(&mut h, side);
                    let b = *d.fill_bounds(&start, dt, temporal);
                    s.same(&b.lower, "lower");
                    s.same(&b.upper, "upper");
                }
                "validate" => {
                    let side = s.side();
                    let q = s.q();
                    let (curls, spread) = (s.spec(), s.spec());
                    let bridge = s.flag();
                    let c = contexts[side as usize].unwrap();
                    let (d, anat) = driver(&mut h, side);
                    let from = d.environment.trace.len();
                    let into = if bridge {
                        DriverOutput::Bridge
                    } else {
                        DriverOutput::Output
                    };
                    let ok = d.validate_locked_pose(anat, &q, &c, &curls, &spread, into);
                    s.same_flag(ok, "ok");
                    let o = if bridge { &d.bridge_output } else { &d.output };
                    same_summary(&mut s, o, &mut statuses);
                    same_sampled(&mut s, d, from);
                }
                "plan" => {
                    let side = s.side();
                    let start = s.q();
                    let (dt, temporal) = (s.f64(), s.flag());
                    let c = contexts[side as usize].unwrap();
                    let (d, anat) = driver(&mut h, side);
                    let from = d.environment.trace.len();
                    d.plan_from(anat, &start, &c, dt, temporal);
                    same_summary(&mut s, &d.output, &mut statuses);
                    same_sampled(&mut s, d, from);
                }
                "restore" => {
                    let side = s.side();
                    let start = s.q();
                    let (dt, temporal) = (s.f64(), s.flag());
                    let c = contexts[side as usize].unwrap();
                    let (d, anat) = driver(&mut h, side);
                    let from = d.environment.trace.len();
                    let ok = d.restore_endpoint_from(anat, &start, &c, dt, temporal);
                    s.same_flag(ok, "ok");
                    same_summary(&mut s, &d.output, &mut statuses);
                    same_sampled(&mut s, d, from);
                }
                "accept" => {
                    let side = s.side();
                    let q = s.q();
                    let (curls, spread) = (s.spec(), s.spec());
                    let c = contexts[side as usize].unwrap();
                    let (d, _) = driver(&mut h, side);
                    d.accept(&q, &c, &curls, &spread);
                    same_accepted(&mut s, d);
                }
                "refresh" => {
                    let side = s.side();
                    let c = contexts[side as usize].unwrap();
                    let (d, _) = driver(&mut h, side);
                    let f = *d.refresh_accepted_forward(&c);
                    s.same(&forward_values(&f), "forward");
                }
                "capture" => {
                    let side = s.side();
                    let (d, _) = driver(&mut h, side);
                    d.capture_accepted_state(&mut snapshots[side as usize]);
                    same_accepted(&mut s, d);
                }
                "restoreState" => {
                    let side = s.side();
                    let (d, _) = driver(&mut h, side);
                    d.restore_accepted_state(&snapshots[side as usize]);
                    same_accepted(&mut s, d);
                }
                "sample" => {
                    let side = s.side();
                    let (d, anat) = driver(&mut h, side);
                    let points: Vec<_> = d.bridge_output.points.iter().rev().copied().collect();
                    let mut rows = d.bridge_output.clearances.clone();
                    let from = d.environment.trace.len();
                    d.sample_environment(anat, &points, &mut rows);
                    same_sampled(&mut s, d, from);
                    s.same(&rows_hash(&rows), "rows");
                }
                "routeReset" | "routeRetime" | "routeTrack" | "routeCommand" | "routeLimit"
                | "routeAbsorb" | "routeStop" | "routeTail" | "routeAccept" => {
                    let side = s.side();
                    let route = &mut routes[side as usize];
                    let c = contexts[side as usize].unwrap();
                    match TAGS[tag] {
                        "routeReset" => route.reset(&s.q()),
                        "routeRetime" => route.retime(s.f64()),
                        "routeTrack" => {
                            let raw = s.q();
                            let (curls, spread) = (s.spec(), s.spec());
                            let dt = s.f64();
                            let (d, anat) = driver(&mut h, side);
                            let from = d.environment.trace.len();
                            let batches = route.track(d, anat, &c, &raw, &curls, &spread, dt);
                            s.same(&[batches as f64], "batches");
                            same_sampled(&mut s, d, from);
                        }
                        "routeCommand" => {
                            let mut out = [0.0; 7];
                            route.command(driver(&mut h, side).0, &mut out);
                            s.same(&out, "command");
                        }
                        "routeLimit" => {
                            let mut command = s.q();
                            let dt = s.f64();
                            let d = &*driver(&mut h, side).0;
                            let accepted = d.accepted_forward;
                            let ok = route.limit_slew(&mut command, &accepted, d, &c, dt);
                            s.same_flag(ok, "limited");
                            s.same(&command, "command");
                        }
                        "routeAbsorb" => route.absorb(&s.q()),
                        "routeStop" => route.begin_stop(s.f64()),
                        "routeTail" => {
                            let mut out = [0.0; 7];
                            route.tail_sample(&mut out);
                            s.same(&out, "tail");
                        }
                        _ => {
                            let q = s.q();
                            route.accept(&q, s.f64());
                        }
                    }
                    same_route(&mut s, &routes[side as usize]);
                }
                "twistStage" | "twistAccept" | "twistReset" => {
                    let side = s.side();
                    let twists = h.twists.as_mut().unwrap();
                    match TAGS[tag] {
                        "twistStage" => twists.stage(&mut h.graph, side),
                        "twistAccept" => twists.accept(&mut h.graph, side),
                        _ => twists.reset(&mut h.graph),
                    }
                    same_touched(&mut s, &h, side);
                }
                "aimShoulder" => {
                    let side = s.side();
                    let dir = s.opt_vec3();
                    let port = ChainPort {
                        p: &h.profile,
                        rest: &h.rest,
                        dt: h.dt,
                        limits: h.limits,
                        fore_roll: &mut h.fore_roll,
                        upper_roll: &mut h.upper_roll,
                        twists: h.twists.as_mut(),
                    };
                    h.chain
                        .aim_shoulder(&h.profile, &mut h.graph, &port, side, dir.as_ref());
                    same_touched(&mut s, &h, side);
                }
                "aimArm" => {
                    let side = s.side();
                    let dirs: [Option<Vec3>; 4] = std::array::from_fn(|_| s.opt_vec3());
                    let twist = s.f64();
                    let palm = s.opt_vec3();
                    let weight = s.f64();
                    h.dt = s.f64();
                    h.limits = s.flag();
                    h.aim_arm_legacy(side, &dirs, twist, palm.as_ref(), weight);
                    same_touched(&mut s, &h, side);
                }
                "releaseSlew" => h.chain.release_slew(),
                "releaseContinuity" => h.chain.release_continuity(),
                "set" => {
                    let node = s.index() as u32;
                    let (p, q) = (s.vec3(), s.quat());
                    h.graph.set_local_position(node, &p);
                    h.graph.set_local_quaternion(node, &q);
                }
                "update" => h.graph.update_matrix_world(0, true),
                "planHook" => {
                    let kind = s.index();
                    let status = STATUSES[s.index()];
                    let error = s.f64();
                    *hook.borrow_mut() = Hook {
                        kind,
                        status,
                        error,
                        calls: 0,
                    };
                }
                other => panic!("unknown record {other}"),
            }
            let hash = graph_hash(&h.graph);
            s.same(&halves(hash), "hash");
        }
        assert_eq!(
            records as f64,
            case.scalar("records", false),
            "{file}: records"
        );
        if recording {
            changes.extend(s.into_recorded_changes());
        }
    }
    let branches: Vec<usize> = (0..6)
        .map(|b| routes.iter().map(|r| r.branches[b]).sum())
        .collect();
    eprintln!("rig-d battery: {seen:?}, plan statuses {statuses:?}, track branches {branches:?}");
    assert!(seen.iter().all(|&k| k > 0), "{seen:?}");
    assert!(statuses.iter().all(|&k| k > 0), "{statuses:?}");
    assert!(branches.iter().all(|&k| k > 0), "{branches:?}");
    changes
}
