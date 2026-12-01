use super::*;
use crate::profile::{BoneSlot, base};
use crate::rig::testkit::{Stream, hash_halves};
use crate::rig::tests::battery::{ReplayResult, apply_diff, replay, replay_recording, same_close};

const DT: f64 = 1.0 / 60.0;
const LEAD_FLOOR: f64 = 0.12;
/// One solver call's own cap on environment batches (`arm-path.ts`).
const SOLVER_CALL: usize = 96;

/// The most one frame may spend, both arms: per arm the goal's solver step, the raw check
/// and the restore of a chain start that is not clear; the frame's checks; then recovery — a
/// restore, a plan from the accepted pose, and the checks of that plan, the stop tail and
/// the hold.
fn frame_bound(dt: f64) -> usize {
    2 * (SOLVER_CALL + 1 + SOLVER_CALL + validation_samples(dt) as usize + 3 * SOLVER_CALL + 3)
}

const TX_METHODS: [&str; 5] = [
    "beginFrame",
    "retime",
    "resetRoute",
    "stageClaspLeader",
    "commit",
];
const AXES_METHODS: [&str; 6] = [
    "ready",
    "legacyMirror",
    "axialMirror",
    "toWorld",
    "tupleToWorld",
    "toCharacter",
];

fn followed_of(s: &mut Stream) -> ArmFollowed {
    let mut f = ArmFollowed::default();
    for side in 0..2 {
        for dir in &mut f.arm_dirs[side] {
            *dir = [s.f64(), s.f64(), s.f64()];
        }
        f.palm_out[side] = [s.f64(), s.f64(), s.f64()];
        f.palm_w[side] = s.f64();
        f.twist[side] = s.f64();
        f.finger_spec[side] = std::array::from_fn(|_| s.f64());
        f.finger_spread_spec[side] = std::array::from_fn(|_| s.f64());
    }
    f
}

/// `transactionResult`, then the notes of a commit.
fn result_values(tx: &ArmTransaction, notes: bool) -> Vec<f64> {
    let w = &tx.work;
    let mut v: Vec<f64> = [
        w.plans,
        w.validations,
        w.repairs,
        w.stop_tails,
        w.holds,
        w.solver_calls,
        w.solver_iterations,
        w.environment_batches,
    ]
    .map(|n| n as f64)
    .to_vec();
    for side in Side::BOTH {
        let r = &tx.routes[side as usize];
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
        v.extend(hash_halves(&flat));
        for flag in [r.projected(), r.solved(), r.stopping(), tx.commanded(side)] {
            v.push(f64::from(u8::from(flag)));
        }
    }
    if notes {
        v.push(tx.notes().len() as f64);
        for n in tx.notes() {
            v.push(n.side as usize as f64);
            v.extend(n.upper_arm);
            v.extend(n.lower_arm);
            v.extend(n.hand);
        }
    }
    v
}

/// `tests/corpora/motion-battery-*`: the director scripts and two extra fixtures, with every
/// recorded `ArmTransaction` and `CharacterFrame` call replayed beside the surrounding rig
/// calls. Expected hashes are the current reviewed baseline.
fn replay_arm_transaction_battery(
    recording: bool,
) -> (ReplayResult, std::collections::BTreeMap<String, usize>) {
    let mut tx: Option<ArmTransaction> = None;
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    let mut extra = |tag: &str, g: &mut Graph, rig: &mut Rig, s: &mut Stream| match tag {
        "txNew" => {
            tx = Some(ArmTransaction::new(CharacterFrame::new(&rig.p), s.f64()));
        }
        "tx" => {
            let tx = tx.as_mut().expect("a transaction");
            let method = TX_METHODS[s.index()];
            s.what = format!("{} tx.{method}", s.what);
            *seen.entry(format!("tx.{method}")).or_default() += 1;
            let heavy = matches!(method, "stageClaspLeader" | "commit");
            if heavy {
                apply_diff(g, s);
            }
            let mut dt = DT;
            match method {
                "beginFrame" => tx.begin_frame(),
                "retime" => tx.retime(s.f64()),
                "resetRoute" => {
                    let side = s.side();
                    let q = s.q();
                    tx.reset_route(side, &q);
                }
                "stageClaspLeader" => {
                    let side = s.side();
                    dt = s.f64();
                    let ready = s.flag();
                    let followed = followed_of(s);
                    tx.stage_clasp_leader(rig, g, &followed, side, dt, ready);
                }
                "commit" => {
                    let (step, rise, turn) = (s.f64(), s.f64(), s.f64());
                    dt = step;
                    let followed = followed_of(s);
                    tx.commit(rig, g, &followed, dt, rise, turn);
                }
                other => panic!("{}: no replay for {other}", s.what),
            }
            let out = result_values(tx, method == "commit");
            if heavy {
                same_close(s, rig, g, &out);
            } else {
                s.same(&hash_halves(&out), "output");
            }
            // `arm-budget.test.ts`: what one frame's commit may spend.
            if method == "commit" {
                let w = tx.work;
                assert!(
                    w.environment_batches <= frame_bound(dt),
                    "{}: {w:?}",
                    s.what
                );
                if w.repairs + w.stop_tails + w.holds == 0 {
                    let checks = 2 * validation_samples(dt) as usize;
                    assert!(w.validations <= checks, "{}: {w:?}", s.what);
                }
            }
        }
        "axes" => {
            let method = AXES_METHODS[s.index()];
            let heavy = s.flag();
            s.what = format!("{} axes.{method}", s.what);
            *seen.entry(format!("axes.{method}")).or_default() += 1;
            if heavy {
                apply_diff(g, s);
            }
            let axes = CharacterFrame::new(&rig.p);
            let opt_bool = |s: &mut Stream| s.flag().then(|| s.flag());
            let mut out = Vec::new();
            let anat = &mut rig.anat;
            match method {
                "ready" => out.push(f64::from(u8::from(axes.ready(anat, g)))),
                "legacyMirror" => out.push(axes.legacy_mirror(s.side())),
                "axialMirror" => {
                    let side = s.side();
                    let ready = opt_bool(s);
                    out.push(axes.axial_mirror(anat, g, side, ready));
                }
                "toWorld" | "tupleToWorld" => {
                    let side = s.side();
                    let value = [s.f64(), s.f64(), s.f64()];
                    let lateral = s.flag().then(|| s.f64());
                    let ready = opt_bool(s);
                    if method == "toWorld" {
                        let mut v = Vec3::default();
                        axes.to_world(anat, g, &mut v, &value, side, lateral, ready);
                        out.extend([v.x, v.y, v.z]);
                    } else {
                        let mut t = [0.0; 3];
                        axes.tuple_to_world(anat, g, &mut t, &value, side, lateral, ready);
                        out.extend(t);
                    }
                }
                "toCharacter" => {
                    let side = s.side();
                    let value = s.vec3();
                    let ready = opt_bool(s);
                    let mut v = Vec3::default();
                    axes.to_character(anat, g, &mut v, &value, side, ready);
                    out.extend([v.x, v.y, v.z]);
                }
                other => panic!("{}: no replay for {other}", s.what),
            }
            if heavy {
                same_close(s, rig, g, &out);
            } else {
                s.same(&hash_halves(&out), "output");
            }
        }
        other => panic!("{}: no replay for {other}", s.what),
    };
    let replay = if recording {
        replay_recording("motion-battery", &mut extra)
    } else {
        replay("motion-battery", &mut extra)
    };
    (replay, seen)
}

fn assert_motion_battery_coverage(
    replay: &ReplayResult,
    seen: &std::collections::BTreeMap<String, usize>,
) {
    assert_eq!(replay.files, 13);
    assert_eq!(replay.fixtures, 6);
    for what in [
        "tx.beginFrame",
        "tx.retime",
        "tx.resetRoute",
        "tx.stageClaspLeader",
        "tx.commit",
        "axes.axialMirror",
        "axes.tupleToWorld",
        "axes.toCharacter",
    ] {
        assert!(
            seen.get(what).is_some_and(|&c| c > 0),
            "{what} never replayed"
        );
    }
    for what in [
        "bootstrapStandingPose",
        "plantLegs",
        "aimArm",
        "limitsEnabled",
    ] {
        assert!(
            replay.seen.get(what).is_some_and(|&c| c > 0),
            "{what} never replayed"
        );
    }
}

fn emit_recorded_expectations(battery: &str, replay: ReplayResult) {
    for change in &replay.changes {
        println!("HASHIDATE_EXPECTATIONS {}", change.json_line());
    }
    println!(
        "HASHIDATE_EXPECTATIONS {{\"type\":\"end\",\"battery\":\"{battery}\",\"files\":{},\"fixtures\":{},\"changes\":{}}}",
        replay.files,
        replay.fixtures,
        replay.changes.len(),
    );
}

#[test]
fn replays_recorded_arm_transaction_and_character_frame_calls_bit_for_bit() {
    let (replay, seen) = replay_arm_transaction_battery(false);
    assert_motion_battery_coverage(&replay, &seen);
}

#[test]
#[ignore = "run through tools/rust-core/record-battery-expectations.ts"]
fn record_current_motion_battery_expectations() {
    let (replay, seen) = replay_arm_transaction_battery(true);
    assert_motion_battery_coverage(&replay, &seen);
    emit_recorded_expectations("motion-battery", replay);
}

/// The base avatar's rig at its standing pose, a transaction whose routes start there, and
/// Body's records holding that pose.
struct Standing {
    g: Graph,
    rig: Rig,
    tx: ArmTransaction,
    followed: ArmFollowed,
}

fn standing() -> Standing {
    let (mut g, p) = base::avatar();
    let rig = Rig::new(p, &mut g);
    let mut tx = ArmTransaction::new(CharacterFrame::new(&rig.p), LEAD_FLOOR);
    let mut followed = ArmFollowed::default();
    for side in Side::BOTH {
        let s = side as usize;
        let state = *rig.accepted_arm_state(side);
        followed.arm_dirs[s] = state.directions;
        followed.palm_out[s] = state.palm;
        followed.palm_w[s] = 1.0;
        followed.finger_spec[s] = state.curls;
        followed.finger_spread_spec[s] = state.spread;
        let q = rig.arm_driver(side).expect("a constrained arm").accepted_q;
        tx.reset_route(side, &q);
    }
    let mut st = Standing {
        g,
        rig,
        tx,
        followed,
    };
    for _ in 0..3 {
        st.frame(0.0);
        assert_eq!(st.tx.notes().len(), 2);
    }
    st
}

impl Standing {
    /// One constrained frame as Body drives it, the hips lifted by `rise`.
    fn frame(&mut self, rise: f64) {
        let Standing {
            g,
            rig,
            tx,
            followed,
        } = self;
        rig.reset(g);
        rig.plant_legs(g, rise, 0.0, false);
        assert!(rig.begin_body_arm_frame(g));
        tx.begin_frame();
        tx.commit(rig, g, followed, DT, rise, 0.0);
    }

    fn refuse(&mut self, checks: &'static [Check]) {
        self.tx.refuse = Some(Box::new(|_, check| checks.contains(&check)));
    }

    fn accepted(&self) -> [([f64; 7], Vec3); 2] {
        Side::BOTH.map(|side| {
            let d = self.rig.arm_driver(side).unwrap();
            (d.accepted_q, d.accepted_forward.wrist)
        })
    }

    fn hand(&mut self, side: Side) -> Vec3 {
        let hand = self.rig.p.bone(BoneSlot::arm(ArmSlot::Hand, side)).unwrap();
        self.g.world_position(hand)
    }

    fn lift_hips(&mut self, by: f64) {
        let hips = self.rig.p.bone(BoneSlot::Hips).unwrap() as usize;
        self.g.position[3 * hips + 1] += by;
    }
}

#[test]
fn brings_an_arm_whose_repairs_are_refused_to_rest_on_the_stop_tail() {
    let mut st = standing();
    st.refuse(&[Check::Command, Check::Restore, Check::Repair]);
    st.frame(0.0);
    let w = st.tx.work;
    assert_eq!((w.repairs, w.stop_tails, w.holds), (0, 2, 0));
    assert!(st.tx.routes.iter().all(|r| r.stopping()));
    assert_eq!(st.tx.notes().len(), 2);
}

#[test]
fn holds_the_accepted_pose_when_the_stop_tail_is_refused() {
    let mut st = standing();
    st.refuse(&[
        Check::Command,
        Check::Restore,
        Check::Repair,
        Check::StopTail,
    ]);
    let before = st.accepted();
    st.frame(0.0);
    let w = st.tx.work;
    assert_eq!((w.repairs, w.stop_tails, w.holds), (0, 0, 2));
    assert_eq!(st.tx.notes().len(), 2);
    for (side, (q, _)) in Side::BOTH.into_iter().zip(before) {
        assert_eq!(st.rig.arm_driver(side).unwrap().accepted_q, q);
    }
}

#[test]
fn transports_the_held_arms_when_even_the_hold_is_refused() {
    let mut st = standing();
    st.refuse(&[
        Check::Command,
        Check::Restore,
        Check::Repair,
        Check::StopTail,
        Check::Hold,
    ]);
    let before = st.accepted();
    let lift = 0.04;
    st.lift_hips(lift);
    st.frame(lift);
    // The first side's failed hold ends the frame's articulation.
    assert_eq!(st.tx.work.holds, 1);
    assert!(st.tx.notes().is_empty());
    for (side, (q, wrist)) in Side::BOTH.into_iter().zip(before) {
        let d = st.rig.arm_driver(side).unwrap();
        assert_eq!(d.accepted_q, q);
        let moved = d.accepted_forward.wrist;
        assert!(
            (moved.y - wrist.y - lift).abs() < 1e-9,
            "{side:?}: {moved:?} {wrist:?}"
        );
        assert!(st.hand(side).distance_to(&moved) < 1e-10);
    }
    // Each commanded route restarts from the pose it still holds.
    assert_eq!(st.tx.routes[0].q_acc, before[0].0);
    assert!(!st.tx.commanded(Side::L) && !st.tx.commanded(Side::R));
}

#[test]
fn restages_the_accepted_arms_when_neither_the_frame_nor_its_transport_commits() {
    let mut st = standing();
    st.refuse(&[
        Check::Command,
        Check::Restore,
        Check::Repair,
        Check::StopTail,
        Check::Hold,
    ]);
    let before = st.accepted();
    // No rise to carry: the transport has nothing of its own to accept.
    st.frame(0.0);
    assert!(st.tx.notes().is_empty());
    for (side, (q, wrist)) in Side::BOTH.into_iter().zip(before) {
        assert_eq!(st.rig.arm_driver(side).unwrap().accepted_q, q);
        assert!(st.hand(side).distance_to(&wrist) < 1e-10, "{side:?}");
    }
}
