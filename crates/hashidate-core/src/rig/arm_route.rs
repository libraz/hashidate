//! `rig/arm-route.ts`: per-frame goal tracking for one constrained arm.
//!
//! Each frame the goal is one bounded solver step continuing its own chain
//! toward the frame's request, or the raw q where that is the same branch. The
//! command is the goal plus a residual carry: where what is shown and the goal
//! part — a gesture starts or ends, a recovery lands elsewhere, a stop tail
//! ends — the gap is carried with its rate and eased out over the lead, as the
//! spine's carry is.
//! When a frame cannot be validated, a quartic tail brings the accepted jet to rest.
//!
//! All arrays are in the solver's q order, relative to the upper arm's parent. The TS reads the
//! driver's `environment` through the driver; here the anatomy it samples arrives with `track`.

// The route indexes several seven-value arrays by the same DOF, as the TS does, and its negated
// comparisons are what let a NaN fail them.
#![allow(clippy::needless_range_loop, clippy::neg_cmp_op_on_partial_ord)]

use crate::anatomy::arm::ArmAnatomy;
use crate::math::f::{atan2, cos, js_max, js_min, sin, sqrt};
use crate::rig::arm_configuration::{
    ArmConfiguration, ArmForwardContext, ArmForwardResult, forward_arm,
};
use crate::rig::arm_driver::{ArmDriver, DriverOutput, LIMIT_SLEW};
use crate::rig::arm_path::plan::{ArmPathBounds, ArmPathStatus, configuration_from_q};
use crate::rig::hands::FingerSpec;

const DOFS: usize = 7;

/// Seconds between locked validations of a frame's arm motion. Sets collision
/// coverage per second rather than per frame, so a slow frame is checked as
/// densely along its path as two fast ones.
pub const VALIDATION_INTERVAL: f64 = 1.0 / 60.0;

/// Most validations one frame may spend, reached below 20 fps. Past it a frame is
/// too long to cover anyway, and the cap keeps a stall from compounding.
pub const MAX_VALIDATION_SAMPLES: f64 = 4.0;

/// Wrist flexion and deviation in q order, which the slew check rate-limits directly.
pub const SLEW_WRIST_DOFS: [usize; 2] = [5, 6];

/// Share of the slew allowance a slowed step settles for, and the evaluations
/// its search may spend. The last 2% is not visible; listen into cover needed
/// at most four evaluations.
const SLEW_FILL: f64 = 0.98;
const SLEW_SEARCH: usize = 6;

// arm-route.ts residualCarry
//
// One derivative of the residual carry: a cubic Hermite from `from` at rate
// `rate` to rest at zero over `duration`, as the spine's carry eases a cut
// rate out. Zero once the duration has passed. `order` is 0 or 1.
pub fn residual_carry(from: f64, rate: f64, duration: f64, time: f64, order: u8) -> f64 {
    if !(duration > 0.0) || time >= duration {
        return 0.0;
    }
    let s = js_max(0.0, time) / duration;
    if order == 0 {
        return from * (1.0 + 2.0 * s) * (1.0 - s) * (1.0 - s)
            + rate * s * (1.0 - s) * (1.0 - s) * duration;
    }
    (from * 6.0 * s * (s - 1.0)) / duration + rate * (1.0 - s) * (1.0 - 3.0 * s)
}

/// The bone rotations the slew check compares; an `ArmForwardResult` provides them, and only its
/// three local rotations are read.
pub type ArmSlewPose = ArmForwardResult;

// arm-route.ts difference
//
// Plane difference taken the short way round; every other DOF is a plain difference.
fn difference(a: &[f64; DOFS], b: &[f64; DOFS], i: usize) -> f64 {
    let d = a[i] - b[i];
    if i == 0 { atan2(sin(d), cos(d)) } else { d }
}

// arm-route.ts stopTail
//
// One derivative of the quartic that brings the jet (x0, v0, a0) to rest with
// zero velocity and acceleration at `h`, held afterwards. `order` is 0, 1 or 2.
pub fn stop_tail(x0: f64, v0: f64, a0: f64, h: f64, t: f64, order: u8) -> f64 {
    if !(h > 0.0) {
        return if order == 0 { x0 } else { 0.0 };
    }
    if t >= h && order != 0 {
        return 0.0;
    }
    let s = js_min(js_max(0.0, t), h);
    let b3 = -(v0 / (h * h) + (2.0 * a0) / (3.0 * h));
    let b4 = v0 / (2.0 * h * h * h) + a0 / (4.0 * h * h);
    if order == 0 {
        return x0 + s * (v0 + s * (0.5 * a0 + s * (b3 + s * b4)));
    }
    if order == 1 {
        return v0 + s * (a0 + s * (3.0 * b3 + s * 4.0 * b4));
    }
    a0 + s * (6.0 * b3 + s * 12.0 * b4)
}

// arm-route.ts clampToBox
//
// Clamp each q component into the bounds. The TS lets `out` alias `q`; in place here is
// `clamp_to_box(&q.clone(), bounds, q)`, the same values.
pub fn clamp_to_box<'o>(
    q: &[f64; DOFS],
    bounds: &ArmPathBounds,
    out: &'o mut [f64; DOFS],
) -> &'o mut [f64; DOFS] {
    for i in 0..DOFS {
        out[i] = js_min(bounds.upper[i], js_max(bounds.lower[i], q[i]));
    }
    out
}

// arm-route.ts validationSamples
//
// Locked validations for one frame of `dt` seconds.
pub fn validation_samples(dt: f64) -> f64 {
    js_min(
        MAX_VALIDATION_SAMPLES,
        js_max(1.0, (dt / VALIDATION_INTERVAL - 1e-9).ceil()),
    )
}

// arm-route.ts armStepWithinSlew
//
// How many times over the slew allowance one step travels: the wrist DOFs
// directly, the three bones as local rotation angles. At most 1 is within.
pub fn arm_step_within_slew(
    from_q: &[f64; DOFS],
    from: &ArmSlewPose,
    to_q: &[f64; DOFS],
    to: &ArmSlewPose,
    dt: f64,
) -> f64 {
    let allowance = LIMIT_SLEW * js_max(0.0, dt) + sqrt(f64::EPSILON);
    let mut step = 0.0;
    for dof in SLEW_WRIST_DOFS {
        step = js_max(step, (to_q[dof] - from_q[dof]).abs());
    }
    step = js_max(
        js_max(
            js_max(step, from.upper_local.angle_to(&to.upper_local)),
            from.lower_local.angle_to(&to.lower_local),
        ),
        from.hand_local.angle_to(&to.hand_local),
    );
    step / allowance
}

/// Goal tracker for one arm; owned by the body, one per side.
#[derive(Clone, Debug)]
pub struct ArmRoute {
    /// Where the solver put this frame's request.
    pub goal_q: [f64; DOFS],
    /// Accepted jet.
    pub q_acc: [f64; DOFS],
    pub v_acc: [f64; DOFS],
    pub a_acc: [f64; DOFS],
    /// Jet the stop tail starts from.
    pub tail0: [f64; DOFS],
    pub tail_v: [f64; DOFS],
    pub tail_a: [f64; DOFS],
    /// The residual carry's start and rate there.
    pub carry_from: [f64; DOFS],
    pub carry_rate: [f64; DOFS],
    /// The goal's rate over the last accepted frame, away from discontinuities.
    goal_velocity: [f64; DOFS],
    goal_prev: [f64; DOFS],

    carry_time: f64,
    carry_duration: f64,
    /// A discontinuity is due: the next track restarts the carry from the accepted jet.
    recarry: bool,
    has_goal_prev: bool,
    projected: bool,
    solved: bool,
    // The last goal was a box step toward raw rather than the chain's own.
    homing: bool,
    stopping: bool,
    tail_t: f64,
    configuration: ArmConfiguration,
    step: [f64; DOFS],
    forward: ArmForwardResult,
    goal_forward: ArmForwardResult,
    /// Shortest carry and stop-tail length, in seconds.
    lead_floor: f64,
    /// How often `track` took each way to its goal, in [`TrackBranch`] order.
    #[cfg(test)]
    pub branches: [usize; 7],
}

/// The ways `track` finds a goal, for the tests that check a run reached each one.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub enum TrackBranch {
    Raw,
    StationaryStep,
    Planned,
    BlockedStep,
    BlockedRestore,
    Reseed,
    Homing,
}

impl ArmRoute {
    // arm-route.ts ArmRoute.constructor
    //
    // `lead_floor`: shortest carry and stop-tail length, in seconds.
    pub fn new(lead_floor: f64) -> ArmRoute {
        ArmRoute {
            goal_q: [0.0; DOFS],
            q_acc: [0.0; DOFS],
            v_acc: [0.0; DOFS],
            a_acc: [0.0; DOFS],
            tail0: [0.0; DOFS],
            tail_v: [0.0; DOFS],
            tail_a: [0.0; DOFS],
            carry_from: [0.0; DOFS],
            carry_rate: [0.0; DOFS],
            goal_velocity: [0.0; DOFS],
            goal_prev: [0.0; DOFS],
            carry_time: 0.0,
            carry_duration: lead_floor,
            recarry: false,
            has_goal_prev: false,
            projected: false,
            solved: false,
            homing: false,
            stopping: false,
            tail_t: 0.0,
            configuration: ArmConfiguration::default(),
            step: [0.0; DOFS],
            forward: ArmForwardResult::default(),
            goal_forward: ArmForwardResult::default(),
            lead_floor,
            #[cfg(test)]
            branches: [0; 7],
        }
    }

    // arm-route.ts ArmRoute.projected
    //
    // The solver moved this frame's goal off the raw q.
    pub fn projected(&self) -> bool {
        self.projected
    }

    // arm-route.ts ArmRoute.solved
    //
    // This frame's goal came from a solver call rather than the raw q itself.
    pub fn solved(&self) -> bool {
        self.solved
    }

    // arm-route.ts ArmRoute.stopping
    pub fn stopping(&self) -> bool {
        self.stopping
    }

    // arm-route.ts ArmRoute.reset
    //
    // Forget the route: `q` is accepted and at rest, with nothing carried.
    pub fn reset(&mut self, q: &[f64; DOFS]) {
        self.q_acc = *q;
        self.v_acc = [0.0; DOFS];
        self.a_acc = [0.0; DOFS];
        self.goal_q = *q;
        self.carry_from = [0.0; DOFS];
        self.carry_rate = [0.0; DOFS];
        self.goal_velocity = [0.0; DOFS];
        self.carry_time = 0.0;
        self.recarry = false;
        self.has_goal_prev = false;
        self.projected = false;
        self.solved = false;
        self.homing = false;
        self.stopping = false;
        self.tail_t = 0.0;
    }

    // arm-route.ts ArmRoute.retime
    //
    // A gesture started, began its exit or ended: carry whatever the goal does
    // next out over `seconds`.
    pub fn retime(&mut self, seconds: f64) {
        self.carry_duration = js_max(seconds, self.lead_floor);
        self.recarry = true;
    }

    // arm-route.ts ArmRoute.track
    //
    // Find this frame's goal for the request `driver` holds, whose analytic
    // inverse is `raw`. One bounded solver step continues the goal's own chain,
    // as the per-frame solve always has. The raw decomposition replaces it only
    // when that step is not still travelling and raw is within one frame's slew
    // of the chain: elsewhere it can be another branch of the same hand, and
    // switching to it is a jump. Only a blocked chain moves to raw's branch, by
    // `reseed`, and the slew and the carry's absorb keep that jump off the
    // committed arm. Returns the environment batches spent.
    #[allow(clippy::too_many_arguments)]
    pub fn track(
        &mut self,
        driver: &mut ArmDriver,
        anat: &mut ArmAnatomy,
        context: &ArmForwardContext,
        raw: &[f64; DOFS],
        curls: &FingerSpec,
        spread: &FingerSpec,
        dt: f64,
    ) -> usize {
        let goal = self.goal_q;
        let planned = driver.plan_from(anat, &goal, context, dt, true);
        let mut batches = planned.environment_batches;
        let status = planned.status;
        let planned_q = planned.q;
        let blocked = status == ArmPathStatus::Blocked;
        let chain_error = planned.position_error;
        let bounds = *driver.fill_bounds(raw, 0.0, false);
        let mut in_box = true;
        let mut i = 0;
        while i < DOFS && in_box {
            in_box = raw[i] >= bounds.lower[i] && raw[i] <= bounds.upper[i];
            i += 1;
        }
        // A chain walked off a stop toward raw keeps walking. Its next plan step
        // descends back to the stop, and the two alternated for as long as the
        // request stood: a held stretch swung its hand at 3 m/s every fourth frame.
        let homing = self.homing && in_box;
        self.homing = false;
        let mut use_raw = (status != ArmPathStatus::Progress || homing) && in_box;
        if use_raw {
            forward_arm(
                configuration_from_q(&self.goal_q, &mut self.configuration),
                &driver.calibration,
                context,
                &mut self.goal_forward,
            );
            forward_arm(
                configuration_from_q(raw, &mut self.configuration),
                &driver.calibration,
                context,
                &mut self.forward,
            );
            use_raw =
                arm_step_within_slew(&self.goal_q, &self.goal_forward, raw, &self.forward, dt)
                    <= 1.0;
        }
        if use_raw {
            use_raw = driver.validate_locked_pose(
                anat,
                raw,
                context,
                curls,
                spread,
                DriverOutput::Bridge,
            );
            batches += driver.bridge_output.environment_batches;
        }
        self.solved = !use_raw;
        #[cfg(test)]
        let branch = |route: &mut ArmRoute, b: TrackBranch| route.branches[b as usize] += 1;
        if use_raw {
            #[cfg(test)]
            branch(self, TrackBranch::Raw);
            self.goal_q = *raw;
        } else if homing && status == ArmPathStatus::Progress {
            let stepped = self.step_toward_raw(driver, anat, context, raw, curls, spread, dt);
            batches += driver.bridge_output.environment_batches;
            #[cfg(test)]
            if stepped {
                branch(self, TrackBranch::Homing);
            }
            self.homing = stepped;
            self.goal_q = if stepped { self.step } else { planned_q };
        } else if status == ArmPathStatus::Stationary {
            // A chain stopped at a minimum of the box short of the request can be a
            // local one; an admissible raw is still reached one box step at a time.
            let stepped =
                in_box && self.step_toward_raw(driver, anat, context, raw, curls, spread, dt);
            if in_box {
                batches += driver.bridge_output.environment_batches;
            }
            #[cfg(test)]
            if stepped {
                branch(self, TrackBranch::StationaryStep);
            }
            self.homing = stepped;
            self.goal_q = if stepped { self.step } else { planned_q };
        } else if status != ArmPathStatus::Blocked {
            #[cfg(test)]
            branch(self, TrackBranch::Planned);
            self.goal_q = planned_q;
        } else {
            // A blocked chain is not always a blocked arm: the solver's step can fail
            // from a corner of the joint box, and holding the goal there would hold
            // it for good. One box step toward an admissible raw keeps it reachable.
            let stepped =
                in_box && self.step_toward_raw(driver, anat, context, raw, curls, spread, dt);
            if in_box {
                batches += driver.bridge_output.environment_batches;
            }
            if stepped {
                #[cfg(test)]
                branch(self, TrackBranch::BlockedStep);
                self.homing = true;
                self.goal_q = self.step;
            } else if driver.restore_endpoint_from(anat, &goal, context, dt, true) {
                #[cfg(test)]
                branch(self, TrackBranch::BlockedRestore);
                // The chain's last goal is not clear in this frame: push it clear first.
                batches += driver.output.environment_batches;
                self.goal_q = driver.output.q;
            } else {
                batches += driver.output.environment_batches;
            }
        }
        if blocked && !in_box && chain_error.is_finite() {
            #[cfg(test)]
            branch(self, TrackBranch::Reseed);
            batches += self.reseed(driver, anat, context, raw, chain_error, dt);
        }
        let mut projected = false;
        let mut i = 0;
        while i < DOFS && !projected {
            projected = self.goal_q[i] != raw[i];
            i += 1;
        }
        self.projected = projected;

        self.carry_time += js_max(0.0, dt);
        if self.recarry || self.stopping {
            // The carry starts at the last accepted frame, from the accepted jet.
            for i in 0..DOFS {
                self.carry_from[i] = difference(&self.q_acc, &self.goal_q, i);
                self.carry_rate[i] = self.v_acc[i] - self.goal_velocity[i];
            }
            self.carry_time = js_max(0.0, dt);
            self.recarry = false;
            self.stopping = false;
        }
        batches
    }

    // arm-route.ts ArmRoute.reseed
    //
    // Take a blocked chain over to the branch the request's own inverse names,
    // where a plan from there misses the request by less than the chain does.
    // Returns the environment batches spent.
    //
    // The chain is a local descent, so it keeps the branch it started on: from
    // listen, whose forearm holds its pronation stop, cover's chain stopped
    // blocked at that stop with a finger on the cheek, 4 cm and 73° of palm off,
    // while the same request from rest settled on the supination stop 1.4 cm and
    // 3° off. `raw` decomposes the request without that history; held to the box,
    // it seeds one plan on the request's branch. The carry eases the switch.
    fn reseed(
        &mut self,
        driver: &mut ArmDriver,
        anat: &mut ArmAnatomy,
        context: &ArmForwardContext,
        raw: &[f64; DOFS],
        chain_error: f64,
        dt: f64,
    ) -> usize {
        let bounds = *driver.fill_bounds(raw, 0.0, false);
        clamp_to_box(raw, &bounds, &mut self.step);
        let step = self.step;
        let seeded = driver.plan_from(anat, &step, context, dt, true);
        if seeded.status != ArmPathStatus::Blocked && seeded.position_error < chain_error {
            self.goal_q = seeded.q;
        }
        seeded.environment_batches
    }

    // arm-route.ts ArmRoute.stepTowardRaw
    //
    // Move from the goal toward `raw` by at most one frame's slew per DOF, the
    // box a plan step searches, into `step`; true when that pose validates.
    #[allow(clippy::too_many_arguments)]
    fn step_toward_raw(
        &mut self,
        driver: &mut ArmDriver,
        anat: &mut ArmAnatomy,
        context: &ArmForwardContext,
        raw: &[f64; DOFS],
        curls: &FingerSpec,
        spread: &FingerSpec,
        dt: f64,
    ) -> bool {
        let goal = self.goal_q;
        let bounds = *driver.fill_bounds(&goal, dt, true);
        for i in 0..DOFS {
            let target = self.goal_q[i] + difference(raw, &self.goal_q, i);
            self.step[i] = js_min(bounds.upper[i], js_max(bounds.lower[i], target));
        }
        let step = self.step;
        driver.validate_locked_pose(anat, &step, context, curls, spread, DriverOutput::Bridge)
    }

    // arm-route.ts ArmRoute.command
    //
    // Commanded q: the goal plus the carry, inside the joint box.
    pub fn command<'o>(
        &self,
        driver: &mut ArmDriver,
        out: &'o mut [f64; DOFS],
    ) -> &'o mut [f64; DOFS] {
        for i in 0..DOFS {
            out[i] = self.goal_q[i]
                + residual_carry(
                    self.carry_from[i],
                    self.carry_rate[i],
                    self.carry_duration,
                    self.carry_time,
                    0,
                );
        }
        let bounds = *driver.fill_bounds(&self.q_acc, 0.0, false);
        let q = *out;
        clamp_to_box(&q, &bounds, out)
    }

    // arm-route.ts ArmRoute.limitSlew
    //
    // Shorten the step from the accepted pose to `command`, in place, to within
    // the slew allowance. Bone angles are not linear in q — rotations about
    // different axes partly cancel over a long step — so one 1/k scale lands
    // over; the share is searched instead (regula falsi, Illinois). Returns
    // whether the command was shortened.
    pub fn limit_slew(
        &mut self,
        command: &mut [f64; DOFS],
        accepted: &ArmSlewPose,
        driver: &ArmDriver,
        context: &ArmForwardContext,
        dt: f64,
    ) -> bool {
        let mut k = self.slew_ratio(command, accepted, driver, context, dt);
        if k <= 1.0 {
            return false;
        }
        for i in 0..DOFS {
            self.step[i] = difference(command, &self.q_acc, i);
        }
        let mut lo = 0.0;
        let mut k_lo = 0.0;
        let mut hi = 1.0;
        let mut k_hi = k;
        let mut retained = 0;
        for _ in 0..SLEW_SEARCH {
            let share = lo + ((1.0 - k_lo) * (hi - lo)) / (k_hi - k_lo);
            for i in 0..DOFS {
                command[i] = self.q_acc[i] + self.step[i] * share;
            }
            k = self.slew_ratio(command, accepted, driver, context, dt);
            if k <= 1.0 {
                lo = share;
                k_lo = k;
                if k >= SLEW_FILL {
                    break;
                }
                if retained < 0 {
                    k_hi = 1.0 + (k_hi - 1.0) / 2.0;
                }
                retained = -1;
            } else {
                hi = share;
                k_hi = k;
                if retained > 0 {
                    k_lo = 1.0 - (1.0 - k_lo) / 2.0;
                }
                retained = 1;
            }
        }
        for i in 0..DOFS {
            command[i] = self.q_acc[i] + self.step[i] * lo;
        }
        true
    }

    // arm-route.ts ArmRoute.absorb
    //
    // The frame committed a pose other than the command: carry from it, at the
    // rate the carry had, so the next frame continues from what was shown.
    pub fn absorb(&mut self, committed: &[f64; DOFS]) {
        for i in 0..DOFS {
            let rate = residual_carry(
                self.carry_from[i],
                self.carry_rate[i],
                self.carry_duration,
                self.carry_time,
                1,
            );
            self.carry_from[i] = difference(committed, &self.goal_q, i);
            self.carry_rate[i] = rate;
        }
        self.carry_time = 0.0;
    }

    // arm-route.ts ArmRoute.beginStop
    //
    // Bring the accepted jet to rest over the lead floor, starting from the last accepted frame.
    pub fn begin_stop(&mut self, dt: f64) {
        self.tail0 = self.q_acc;
        self.tail_v = self.v_acc;
        self.tail_a = self.a_acc;
        self.tail_t = js_max(0.0, dt);
        self.stopping = true;
    }

    // arm-route.ts ArmRoute.tailSample
    //
    // The stop tail at the current time.
    pub fn tail_sample<'o>(&self, out: &'o mut [f64; DOFS]) -> &'o mut [f64; DOFS] {
        for i in 0..DOFS {
            out[i] = stop_tail(
                self.tail0[i],
                self.tail_v[i],
                self.tail_a[i],
                self.lead_floor,
                self.tail_t,
                0,
            );
        }
        out
    }

    // arm-route.ts ArmRoute.accept
    //
    // Record the committed q, and the goal's own rate where it was continuous.
    pub fn accept(&mut self, q: &[f64; DOFS], dt: f64) {
        if dt > 0.0 {
            for i in 0..DOFS {
                let v = difference(q, &self.q_acc, i) / dt;
                self.a_acc[i] = (v - self.v_acc[i]) / dt;
                self.v_acc[i] = v;
                self.goal_velocity[i] = if self.has_goal_prev {
                    difference(&self.goal_q, &self.goal_prev, i) / dt
                } else {
                    0.0
                };
            }
        }
        self.q_acc = *q;
        self.goal_prev = self.goal_q;
        self.has_goal_prev = true;
    }

    // arm-route.ts ArmRoute.slewRatio
    //
    // How many times over the slew allowance the step from the accepted pose to `q` is.
    pub fn slew_ratio(
        &mut self,
        q: &[f64; DOFS],
        accepted: &ArmSlewPose,
        driver: &ArmDriver,
        context: &ArmForwardContext,
        dt: f64,
    ) -> f64 {
        forward_arm(
            configuration_from_q(q, &mut self.configuration),
            &driver.calibration,
            context,
            &mut self.forward,
        );
        arm_step_within_slew(&self.q_acc, accepted, q, &self.forward, dt)
    }
}

#[cfg(test)]
mod tests;
