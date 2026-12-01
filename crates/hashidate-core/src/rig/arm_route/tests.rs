use super::*;
use crate::corpus_replay::Corpus;
use crate::math::f::js_round;
use crate::math::{Quat, Vec3};
use crate::profile::Side;
use crate::rig::arm_path::plan::ArmPathPlanOutput;
use crate::rig::hands::EMPTY_SPEC;
use crate::rig::testkit::{Driven, close};
use core::f64::consts::PI;
use std::cell::RefCell;
use std::rc::Rc;

/// Any positive length; the body passes its own lead floor.
const TAIL: f64 = 0.2;
const NO_FINGERS: FingerSpec = EMPTY_SPEC;

struct Scene {
    h: Driven,
    context: ArmForwardContext,
}

impl Scene {
    fn new() -> Scene {
        let mut h = Driven::new();
        assert!(h.anat.update(&mut h.graph));
        let context = h.context(Side::R);
        h.capture_volume_frame(Side::R);
        Scene { h, context }
    }

    fn driver(&mut self) -> (&mut ArmDriver, &mut ArmAnatomy) {
        self.h.driver(Side::R)
    }

    fn pose_of(&mut self, q: &[f64; DOFS]) -> ArmForwardResult {
        let context = self.context;
        let (driver, _) = self.driver();
        let mut c = driver.accepted_configuration;
        let mut out = ArmForwardResult::default();
        forward_arm(
            configuration_from_q(q, &mut c),
            &driver.calibration,
            &context,
            &mut out,
        );
        out
    }

    fn validates(&mut self, q: &[f64; DOFS]) -> bool {
        let context = self.context;
        let (driver, anat) = self.driver();
        let accepted = driver.accepted_configuration;
        driver.request_for_configuration(&accepted, &context, &NO_FINGERS, &NO_FINGERS);
        driver.validate_locked_pose(
            anat,
            q,
            &context,
            &NO_FINGERS,
            &NO_FINGERS,
            DriverOutput::Bridge,
        )
    }

    /// Point the driver's request at `q`, as the body's composed request would for its raw q.
    fn request_at(&mut self, q: &[f64; DOFS]) {
        let context = self.context;
        let (driver, _) = self.driver();
        let mut c = driver.accepted_configuration;
        configuration_from_q(q, &mut c);
        driver.request_for_configuration(&c, &context, &NO_FINGERS, &NO_FINGERS);
    }

    fn track(&mut self, route: &mut ArmRoute, raw: &[f64; DOFS], dt: f64) -> usize {
        let context = self.context;
        let (driver, anat) = self.driver();
        route.track(driver, anat, &context, raw, &NO_FINGERS, &NO_FINGERS, dt)
    }

    fn command(&mut self, route: &ArmRoute) -> [f64; DOFS] {
        let mut out = [0.0; DOFS];
        route.command(self.driver().0, &mut out);
        out
    }
}

/// An arm held out to the side, well clear of the body.
fn sideways() -> [f64; DOFS] {
    let mut q = [0.0; DOFS];
    q[1] = 0.5 * PI;
    q[3] = 0.4;
    q
}

/// `base` with the forearm rolled `excess` past its range on one side.
fn over_rolled(driver: &ArmDriver, base: &[f64; DOFS], excess: f64) -> [f64; DOFS] {
    let mut q = *base;
    let [lo, hi] = driver.calibration.joints.elbow.rotation.max;
    q[4] = if excess > 0.0 {
        hi + excess
    } else {
        lo + excess
    };
    q
}

fn bits(q: &[f64]) -> Vec<u64> {
    q.iter().map(|v| v.to_bits()).collect()
}

// --- closed-form curves --------------------------------------------------------------------

#[test]
fn brings_the_stop_tail_to_rest_at_h_and_holds_it() {
    for [x0, v0, a0] in [[0.1, 1.5, 0.0], [-0.4, -3.0, 20.0], [0.0, 0.2, -8.0]] {
        assert_eq!(stop_tail(x0, v0, a0, TAIL, 0.0, 0), x0);
        assert_eq!(stop_tail(x0, v0, a0, TAIL, 0.0, 1), v0);
        assert_eq!(stop_tail(x0, v0, a0, TAIL, 0.0, 2), a0);
        close(stop_tail(x0, v0, a0, TAIL, TAIL * (1.0 - 1e-12), 1), 0.0, 9);
        close(stop_tail(x0, v0, a0, TAIL, TAIL * (1.0 - 1e-12), 2), 0.0, 8);
        let rest = stop_tail(x0, v0, a0, TAIL, TAIL, 0);
        for t in [TAIL * 1.5, TAIL * 10.0] {
            assert_eq!(stop_tail(x0, v0, a0, TAIL, t, 0), rest);
            assert_eq!(stop_tail(x0, v0, a0, TAIL, t, 1), 0.0);
            assert_eq!(stop_tail(x0, v0, a0, TAIL, t, 2), 0.0);
        }
    }
}

#[test]
fn clamps_into_a_box_in_place() {
    let mut q = [4.0, -1.0, 0.5, 2.0, 0.0, 0.0, 0.0];
    let bounds = ArmPathBounds {
        lower: [-3.0, 0.0, -1.0, 0.0, -1.0, -1.0, -1.0],
        upper: [3.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
    };
    let from = q;
    clamp_to_box(&from, &bounds, &mut q);
    assert_eq!(q, [3.0, 0.0, 0.5, 1.0, 0.0, 0.0, 0.0]);
}

#[test]
fn validates_at_a_fixed_density_per_second_capped() {
    assert_eq!(VALIDATION_INTERVAL, 1.0 / 60.0);
    assert_eq!(validation_samples(1.0 / 120.0), 1.0);
    assert_eq!(validation_samples(1.0 / 60.0), 1.0);
    assert_eq!(validation_samples(1.0 / 30.0), 2.0);
    assert_eq!(validation_samples(1.0 / 20.0), 3.0);
    assert_eq!(validation_samples(1.0 / 5.0), MAX_VALIDATION_SAMPLES);
}

#[test]
fn validation_samples_replays_its_corpus_bit_for_bit() {
    let corpus = Corpus::load("validationSamples");
    assert!(corpus.cases() > 0);
    for case in corpus.iter() {
        let got = validation_samples(case.scalar("dt", false));
        assert_eq!(got.to_bits(), case.scalar("return", true).to_bits());
    }
}

#[test]
fn measures_a_step_against_the_slew_allowance() {
    let dt = 1.0 / 60.0;
    let a = ArmForwardResult::default();
    let mut b = ArmForwardResult::default();
    let qa = [0.0; DOFS];
    let mut qb = [0.0; DOFS];
    assert_eq!(arm_step_within_slew(&qa, &a, &qb, &b, dt), 0.0);
    qb[5] = 2.0 * LIMIT_SLEW * dt;
    close(arm_step_within_slew(&qa, &a, &qb, &b, dt), 2.0, 6);
    qb[5] = 0.0;
    b.lower_local =
        *Quat::default().set_from_axis_angle(&Vec3::new(0.0, 0.0, 1.0), 0.5 * LIMIT_SLEW * dt);
    close(arm_step_within_slew(&qa, &a, &qb, &b, dt), 0.5, 6);
}

// --- arm route slew ------------------------------------------------------------------------

#[test]
fn shortens_a_long_multi_axis_step_to_just_inside_the_allowance_along_the_step() {
    let dt = 1.0 / 60.0;
    let mut s = Scene::new();
    let from = sideways();
    let mut route = ArmRoute::new(TAIL);
    route.reset(&from);
    let accepted = s.pose_of(&from);
    let mut target = from;
    target[0] += 0.6;
    target[2] += 0.5;
    target[3] += 0.7;
    target[4] += 0.4;
    let k = arm_step_within_slew(&from, &accepted, &target, &s.pose_of(&target), dt);
    // One 1/k scale lands over: the bone angles are not linear in q.
    let once: [f64; DOFS] = std::array::from_fn(|i| from[i] + (target[i] - from[i]) / k);
    assert!(arm_step_within_slew(&from, &accepted, &once, &s.pose_of(&once), dt) > 1.0);

    let mut command = target;
    let context = s.context;
    assert!(route.limit_slew(&mut command, &accepted, s.driver().0, &context, dt));
    let ratio = arm_step_within_slew(&from, &accepted, &command, &s.pose_of(&command), dt);
    assert!(ratio <= 1.0);
    assert!(ratio >= 0.98);
    let share = (command[3] - from[3]) / (target[3] - from[3]);
    for i in 0..DOFS {
        close(command[i] - from[i], (target[i] - from[i]) * share, 12);
    }
}

#[test]
fn leaves_a_step_within_the_allowance_alone() {
    let dt = 1.0 / 60.0;
    let mut s = Scene::new();
    let from = sideways();
    let mut route = ArmRoute::new(TAIL);
    route.reset(&from);
    let mut command = from;
    command[3] += 0.5 * LIMIT_SLEW * dt;
    let before = command;
    let accepted = s.pose_of(&from);
    let context = s.context;
    assert!(!route.limit_slew(&mut command, &accepted, s.driver().0, &context, dt));
    assert_eq!(command, before);
}

// --- arm route goal ------------------------------------------------------------------------

#[test]
fn takes_an_admissible_raw_q_on_the_chain_for_one_settled_step_and_one_check() {
    let mut s = Scene::new();
    let raw = sideways();
    s.request_at(&raw);
    let mut route = ArmRoute::new(TAIL);
    route.reset(&raw);
    let batches = s.track(&mut route, &raw, 1.0 / 60.0);
    assert_eq!(batches, 2);
    assert!(!route.solved());
    assert!(!route.projected());
    assert_eq!(bits(&route.goal_q), bits(&raw));
}

#[test]
fn solves_a_raw_q_past_the_joint_range_into_it() {
    let mut s = Scene::new();
    let raw = over_rolled(s.driver().0, &sideways(), 0.2);
    s.request_at(&raw);
    let mut route = ArmRoute::new(TAIL);
    route.reset(&sideways());
    s.track(&mut route, &raw, 1.0 / 60.0);
    assert!(route.solved());
    assert!(route.projected());
    let hi = s.driver().0.calibration.joints.elbow.rotation.max[1];
    assert!(route.goal_q[4] <= hi + 1e-12);
    let goal = route.goal_q;
    assert!(s.validates(&goal));
}

/// The shallowest grid pose whose only clearance violations are finger rows
/// against the face, found by reading the rows the locked validation sampled.
fn face_only_pose(s: &mut Scene) -> Option<[f64; DOFS]> {
    let joints = s.driver().0.calibration.joints.clone();
    let [rot_lo, rot_hi] = joints.shoulder.rotation.max;
    let [flex_lo, flex_hi] = joints.elbow.flexion.max;
    let mut best = None;
    let mut best_depth = f64::INFINITY;
    let mut q = [0.0; DOFS];
    let mut plane = 60.0;
    while plane <= 150.0 {
        let mut lift = 0.3;
        while lift <= 0.95 {
            for r in 0..=4 {
                for f in 0..=6 {
                    q[0] = plane * (PI / 180.0);
                    q[1] = lift * PI;
                    q[2] = rot_lo + ((rot_hi - rot_lo) * f64::from(r)) / 4.0;
                    q[3] = flex_lo + ((flex_hi - flex_lo) * f64::from(f)) / 6.0;
                    s.driver().0.environment.last_rows.clear();
                    if s.validates(&q) {
                        continue;
                    }
                    let (mut face, mut other) = (0.0, 0.0);
                    for row in &s.driver().0.environment.last_rows {
                        if !(row.valid && row.distance < 0.0) {
                            continue;
                        }
                        if row.key.unwrap() % 3 == 2 {
                            face = js_max(face, -row.distance);
                        } else {
                            other = js_max(other, -row.distance);
                        }
                    }
                    if other == 0.0 && face > 0.002 && face < best_depth {
                        best_depth = face;
                        best = Some(q);
                    }
                }
            }
            lift += 0.08;
        }
        plane += 15.0;
    }
    best
}

#[test]
fn solves_a_hand_inside_the_face_to_a_feasible_pose() {
    let mut s = Scene::new();
    let in_face = face_only_pose(&mut s).expect("no grid pose puts only fingers inside the face");
    assert!(!s.validates(&in_face));
    s.request_at(&in_face);
    let mut route = ArmRoute::new(TAIL);
    route.reset(&s.driver().0.accepted_q);
    s.track(&mut route, &in_face, 1.0 / 60.0);
    assert!(route.solved());
    assert!(route.projected());
    let goal = route.goal_q;
    assert!(s.validates(&goal));
}

// --- arm route tracking --------------------------------------------------------------------

#[test]
fn eases_the_residual_carry_from_its_jet_to_rest_over_the_duration() {
    for [from, rate, t_end] in [[0.3, 0.0, 0.4], [-0.2, 3.0, 0.12], [0.05, -1.0, 0.9]] {
        close(residual_carry(from, rate, t_end, 0.0, 0), from, 12);
        close(residual_carry(from, rate, t_end, 0.0, 1), rate, 12);
        close(
            residual_carry(from, rate, t_end, t_end * (1.0 - 1e-12), 0),
            0.0,
            9,
        );
        close(
            residual_carry(from, rate, t_end, t_end * (1.0 - 1e-12), 1),
            0.0,
            9,
        );
        assert_eq!(residual_carry(from, rate, t_end, 2.0 * t_end, 0), 0.0);
        let t = 0.37 * t_end;
        let h = 1e-6;
        let slope = (residual_carry(from, rate, t_end, t + h, 0)
            - residual_carry(from, rate, t_end, t - h, 0))
            / (2.0 * h);
        close(residual_carry(from, rate, t_end, t, 1), slope, 5);
    }
}

struct Run {
    route: ArmRoute,
    from: [f64; DOFS],
    raw: [f64; DOFS],
    commands: Vec<[f64; DOFS]>,
    dt: f64,
}

/// Accept every command toward a raw q that moved off the accepted one in a single step.
fn run(s: &mut Scene, hz: f64, seconds: f64, lead: f64, jump: f64) -> Run {
    let from = sideways();
    let mut raw = from;
    raw[3] += jump;
    raw[2] -= jump / 2.0;
    let mut route = ArmRoute::new(TAIL);
    route.reset(&from);
    route.retime(lead);
    let dt = 1.0 / hz;
    let mut commands = Vec::new();
    let context = s.context;
    for _ in 0..js_round(seconds * hz) as usize {
        s.request_at(&raw);
        let q = route.q_acc;
        s.driver().0.accept(&q, &context, &NO_FINGERS, &NO_FINGERS);
        s.track(&mut route, &raw, dt);
        let out = s.command(&route);
        route.accept(&out, dt);
        commands.push(out);
    }
    Run {
        route,
        from,
        raw,
        commands,
        dt,
    }
}

#[test]
fn carries_the_last_command_into_a_goal_that_jumped_and_eases_it_out_over_the_lead() {
    let mut s = Scene::new();
    let lead = 0.3;
    let r = run(&mut s, 60.0, 0.5, lead, 0.2);
    // The first frame is one carry step from where the arm was, not at the goal.
    assert!((r.commands[0][3] - r.from[3]).abs() < 0.01);
    assert!((r.commands[0][3] - r.raw[3]).abs() > 0.15);
    // The lead later the carry is spent.
    let done = r.commands[(lead / r.dt).ceil() as usize];
    for i in 0..DOFS {
        close(done[i], r.raw[i], 12);
    }
}

#[test]
fn samples_the_same_carry_at_20_60_and_120_hz() {
    let mut s = Scene::new();
    let samples: Vec<Vec<[f64; DOFS]>> = [20.0, 60.0, 120.0]
        .iter()
        .map(|&hz| {
            // Small enough to be one frame's step even at 120 Hz, so every rate has the same goal.
            let r = run(&mut s, hz, 0.3, 0.3, 0.05);
            let every = (hz / 20.0) as usize;
            r.commands
                .iter()
                .enumerate()
                .filter(|(k, _)| (k + 1) % every == 0)
                .map(|(_, c)| *c)
                .collect()
        })
        .collect();
    assert_eq!(samples[0].len(), 6);
    for other in &samples[1..] {
        for (k, c) in other.iter().enumerate() {
            for i in 0..DOFS {
                close(c[i], samples[0][k][i], 12);
            }
        }
    }
    // Something was carried: the first sample is still well short of the last.
    assert!((samples[0][0][3] - samples[0][5][3]).abs() > 0.01);
}

#[test]
fn carries_on_from_an_absorbed_pose() {
    let mut s = Scene::new();
    let mut r = run(&mut s, 60.0, 0.1, 0.3, 0.2);
    let mut committed = s.command(&r.route);
    for c in &mut committed[1..] {
        *c -= 0.002;
    }
    r.route.absorb(&committed);
    let after = s.command(&r.route);
    for i in 0..DOFS {
        close(after[i], committed[i], 12);
    }
}

#[test]
fn stops_from_the_accepted_jet_one_frame_on() {
    let mut s = Scene::new();
    let mut r = run(&mut s, 60.0, 0.1, 0.3, 0.2);
    r.route.begin_stop(r.dt);
    assert!(r.route.stopping());
    let mut out = [0.0; DOFS];
    r.route.tail_sample(&mut out);
    for i in 0..DOFS {
        let route = &r.route;
        let want = stop_tail(
            route.q_acc[i],
            route.v_acc[i],
            route.a_acc[i],
            TAIL,
            r.dt,
            0,
        );
        assert_eq!(out[i].to_bits(), want.to_bits());
    }
}

// --- arm route recovery --------------------------------------------------------------------

/// A hand brought in to the chest with the forearm, wrist flexion and
/// deviation all on their stops, as a heart held in front of it leaves them.
fn pinned(s: &mut Scene) -> [f64; DOFS] {
    let joints = &s.driver().0.calibration.joints;
    [
        1.556,
        0.299,
        -0.181,
        1.655,
        joints.elbow.rotation.max[1],
        joints.wrist.flexion.max[0],
        joints.wrist.deviation.max[0],
    ]
}

#[test]
fn reaches_an_admissible_raw_q_at_rest_when_a_plan_leaves_the_goal() {
    for status in [ArmPathStatus::Blocked, ArmPathStatus::Stationary] {
        let mut s = Scene::new();
        let from = pinned(&mut s);
        let rest = [0.436, 0.336, -0.841, 0.177, 0.512, 0.049, -0.001];
        assert!(s.validates(&from));
        assert!(s.validates(&rest));
        // On a real mesh the solver's step can fail from a clear start on the
        // stops, or stop at a local minimum there: q stays where it started.
        s.driver().0.plan_hook = Some(Box::new(
            move |_, start: &[f64; DOFS], out: &mut ArmPathPlanOutput| {
                out.status = status;
                out.q = *start;
            },
        ));
        let mut route = ArmRoute::new(TAIL);
        route.reset(&from);
        let dt = 1.0 / 60.0;
        let context = s.context;
        let mut reached = None;
        for k in 0..60 {
            s.request_at(&rest);
            let q = route.q_acc;
            s.driver().0.accept(&q, &context, &NO_FINGERS, &NO_FINGERS);
            s.track(&mut route, &rest, dt);
            let command = s.command(&route);
            route.accept(&command, dt);
            let gap = (0..DOFS).fold(0.0, |g, i| js_max(g, (route.goal_q[i] - rest[i]).abs()));
            if gap < 1e-9 {
                reached = Some(k);
                break;
            }
        }
        // One box step per frame at the slew limit covers the widest DOF.
        let widest = (0..DOFS).fold(0.0, |w, i| js_max(w, (rest[i] - from[i]).abs()));
        let reached = reached.unwrap_or_else(|| panic!("{status:?}: never reached"));
        assert!(
            reached as f64 <= (widest / (LIMIT_SLEW * dt)).ceil(),
            "{status:?}"
        );
    }
}

#[test]
fn keeps_walking_to_raw_when_the_plan_would_return_to_the_stop() {
    let mut s = Scene::new();
    let from = pinned(&mut s);
    let rest = [0.436, 0.336, -0.841, 0.177, 0.512, 0.049, -0.001];
    // The chain rests on the stops and descends back to them from anywhere else.
    s.driver().0.plan_hook = Some(Box::new(
        move |_, start: &[f64; DOFS], out: &mut ArmPathPlanOutput| {
            if bits(start) == bits(&rest) {
                out.status = ArmPathStatus::Settled;
                out.q = rest;
                return;
            }
            let at_stop = bits(start) == bits(&from);
            out.status = if at_stop {
                ArmPathStatus::Stationary
            } else {
                ArmPathStatus::Progress
            };
            out.q = from;
        },
    ));
    let mut route = ArmRoute::new(TAIL);
    route.reset(&from);
    let dt = 1.0 / 60.0;
    let context = s.context;
    let widest = (0..DOFS).fold(0.0, |w, i| js_max(w, (rest[i] - from[i]).abs()));
    let frames = (widest / (LIMIT_SLEW * dt)).ceil() as usize;
    for _ in 0..=frames {
        s.request_at(&rest);
        let q = route.q_acc;
        s.driver().0.accept(&q, &context, &NO_FINGERS, &NO_FINGERS);
        s.track(&mut route, &rest, dt);
        let command = s.command(&route);
        route.accept(&command, dt);
    }
    assert_eq!(bits(&route.goal_q), bits(&rest));
    assert_eq!(route.branches[TrackBranch::StationaryStep as usize], 1);
    assert!(route.branches[TrackBranch::Homing as usize] > 0);
}

#[test]
fn a_stationary_plan_keeps_the_goal_without_recovery() {
    let mut s = Scene::new();
    let from = sideways();
    let raw = over_rolled(s.driver().0, &from, 0.2);
    s.request_at(&raw);
    let planned = Rc::new(RefCell::new(None));
    let seen = planned.clone();
    s.driver().0.plan_hook = Some(Box::new(
        move |_, _: &[f64; DOFS], out: &mut ArmPathPlanOutput| {
            out.status = ArmPathStatus::Stationary;
            *seen.borrow_mut() = Some(out.q);
        },
    ));
    let before = s.driver().0.calls;
    let mut route = ArmRoute::new(TAIL);
    route.reset(&from);

    s.track(&mut route, &raw, 1.0 / 60.0);

    let after = s.driver().0.calls;
    let planned = planned.borrow().expect("a plan");
    assert_eq!(after.restore_endpoint_from, before.restore_endpoint_from);
    assert_eq!(after.validate_locked_pose, before.validate_locked_pose);
    assert_eq!(bits(&route.goal_q), bits(&planned));
}

#[test]
fn reseeds_a_blocked_chain_from_raw_held_to_the_box_only_when_it_misses_by_less() {
    for (status, error, taken) in [
        (ArmPathStatus::Progress, 0.01, true),
        (ArmPathStatus::Progress, 0.09, false),
        (ArmPathStatus::Blocked, 0.01, false),
    ] {
        let mut s = Scene::new();
        let from = sideways();
        let raw = over_rolled(s.driver().0, &from, 0.2);
        s.request_at(&raw);
        let starts = Rc::new(RefCell::new(Vec::new()));
        let seeded = Rc::new(RefCell::new(None));
        let (st, se) = (starts.clone(), seeded.clone());
        let first = s.driver().0.calls.plan_from;
        s.driver().0.plan_hook = Some(Box::new(
            move |call, start: &[f64; DOFS], out: &mut ArmPathPlanOutput| {
                st.borrow_mut().push(*start);
                if call == first {
                    // The chain: stuck where it started, 5 cm off.
                    out.status = ArmPathStatus::Blocked;
                    out.position_error = 0.05;
                    out.q = *start;
                } else {
                    out.status = status;
                    out.position_error = error;
                    *se.borrow_mut() = Some(out.q);
                }
            },
        ));
        let mut route = ArmRoute::new(TAIL);
        route.reset(&from);

        s.track(&mut route, &raw, 1.0 / 60.0);

        let starts = starts.borrow();
        assert_eq!(starts.len(), 2);
        let mut held = [0.0; DOFS];
        let bounds = *s.driver().0.fill_bounds(&raw, 0.0, false);
        clamp_to_box(&raw, &bounds, &mut held);
        assert_eq!(bits(&starts[1]), bits(&held));
        let seeded = seeded.borrow().expect("a seeded plan");
        assert_eq!(
            bits(&route.goal_q) == bits(&seeded),
            taken,
            "{status:?} {error}"
        );
    }
}
