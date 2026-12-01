//! `rig/arm-path.ts` `ArmStepSolver`: a damped, box- and clearance-constrained numerical stepper
//! over raw FK.
//!
//! The TS holds its seventeen path states as named fields and passes them to its methods by
//! reference; here they live in one table, named by the indices below, so a method can read one
//! state while it writes another. The resolved bounds the TS passes beside `this` are a copy taken
//! once per call, as nothing writes them after `createBounds`. The TS instance scratch that every
//! method writes before it reads (the retraction vectors, the forced-row scratch) is local.
//!
//! The TS `rowMap` is the registered key list itself: a key's row is its position there, which is
//! the order the map was filled in, and during registration the map holds exactly the keys
//! registered so far. Every buffer is allocated at construction or when the environment's row
//! count changes, as in the TS. A broken clearance-row contract panics with the TS message.
//!
//! Nothing a call reads was written by an earlier call: the solver keeps no pose history.

// The solver indexes several buffers by the same row and joint, as the TS does, and its negated
// comparisons are what let a NaN fail them.
#![allow(clippy::needless_range_loop, clippy::neg_cmp_op_on_partial_ord)]

use super::plan::{
    ArmPathBounds, ArmPathClearance, ArmPathEnvironment, ArmPathPlanOutput, ArmPathPoint,
    ArmPathRequest, ArmPathStatus, ClearanceKey, DEVIATION_COMFORT_MARGIN,
    DEVIATION_COMFORT_WEIGHT, DIFFERENCE_SCALE, DIRECTION_COMPONENTS, DOFS, FULL_TURN, LANDMARKS,
    LEXICAL_EPSILON, MAX_ENVIRONMENT_BATCHES, MAX_ITERATIONS, MAX_LINE_SEARCHES, MAX_SWEEP_DEPTH,
    PathState, RESTORE_MARGIN, RESTORE_OVERSHOOT, RESTORE_REACH_LIMIT, ResolvedBounds,
    SETTLED_ORIENTATION, SETTLED_POSITION_FRACTION, STATIONARY_FRACTION, clone_rows,
    configuration_from_q, copy_forward, create_bounds, dot_row, finite_spec, finite_vector,
    halvings, make_state, proxy_points, valid_context, valid_forward,
};
use crate::anatomy::joints::{HAND_CONTACT, TORSO_ARM_START, TORSO_SAMPLES};
use crate::anatomy::strain::elevation_ceiling;
use crate::math::f::{acos, atan2, cos, hypot, hypot3, js_max, js_min, sqrt};
use crate::math::{Vec3, clamp};
use crate::rig::arm_configuration::{
    ArmCalibration, ArmDirections, ArmForwardContext, ArmForwardResult,
    configuration_of_directions, forward_arm,
};
use crate::rig::arm_qp::{
    CONSTRAINT_EPSILON, QpResult, QpScratch, make_qp_scratch, solve_dual_active_set,
};
use crate::rig::hand_geometry::{
    HandGeometryCalibration, HandGeometrySample, make_hand_geometry_sample, sample_hand_geometry,
};
use core::f64::consts::PI;

// The path states, in the TS `allStates` order.
const CURRENT: usize = 0;
const ORIGINAL_START: usize = 1;
const CERTIFIED_CHECKPOINT: usize = 2;
const CANDIDATE: usize = 3;
const PROBE_PLUS: usize = 4;
const PROBE_MINUS: usize = 5;
/// The first of the three `quarterStates`.
const QUARTER: usize = 6;
/// The first of the `MAX_SWEEP_DEPTH` `recursiveStates`.
const RECURSIVE: usize = QUARTER + 3;
const STATE_COUNT: usize = RECURSIVE + MAX_SWEEP_DEPTH;
/// The TS `clearanceStates`: the states whose rows are ever sampled or copied.
const CLEARANCE_STATES: [usize; 5] = [
    CURRENT,
    ORIGINAL_START,
    CERTIFIED_CHECKPOINT,
    CANDIDATE,
    QUARTER,
];

/// A damped, box- and clearance-constrained numerical stepper over raw FK.
pub struct ArmStepSolver {
    calibration: ArmCalibration,
    hand_geometry: HandGeometryCalibration,
    template_points: Vec<ArmPathPoint>,
    states: Vec<PathState>,
    prepared_sweep_fractions: [f64; MAX_ENVIRONMENT_BATCHES],
    prepared_sweep_count: usize,
    reserved_sweep_fractions: [f64; MAX_ENVIRONMENT_BATCHES],
    reserved_sweep_count: usize,
    has_certified_progress: bool,
    current_is_certified: bool,
    resolved_bounds: ResolvedBounds,
    hand_sample: HandGeometrySample,
    local_finger_points: Vec<Vec3>,
    target_wrist: Vec3,
    target_hand: Vec3,
    target_palm: Vec3,
    target_elbow: Vec3,
    target_landmarks: [f64; LANDMARKS * DIRECTION_COMPONENTS],
    residual: [f64; LANDMARKS * DIRECTION_COMPONENTS],
    pole_gradient: [f64; 2],
    pole_ray: f64,
    jacobian: [f64; LANDMARKS * DIRECTION_COMPONENTS * DOFS],
    elbow_jacobian: [f64; DIRECTION_COMPONENTS * DOFS],
    projected_elbow_jacobian: [f64; DIRECTION_COMPONENTS * DOFS],
    secondary_vector: [f64; DOFS],
    comfort_row: [f64; DOFS],
    point_jacobian: Vec<f64>,
    trial_q: [f64; DOFS],
    normal_matrix: [f64; DOFS * DOFS],
    hessian: [f64; DOFS * DOFS],
    cholesky: [f64; DOFS * DOFS],
    right_hand: [f64; DOFS],
    solved: [f64; DOFS],
    solve_scratch: [f64; DOFS],
    qp_delta: [f64; DOFS],
    primary_delta: [f64; DOFS],
    primary_basis_count: usize,
    primary_rank_threshold: f64,
    qp_a: Vec<f64>,
    qp_b: Vec<f64>,
    qp_z: Vec<f64>,
    qp_lambda: Vec<f64>,
    qp_scratch: QpScratch,
    /// Why the last `make_constrained_step` returned; `None` is the TS `'rejected'`, a false
    /// outside the kernel.
    last_qp_result: Option<QpResult>,
    /// The last successful constrained step leaned on a temporal box row.
    last_step_temporal: bool,
    /// The keys in row order, which is also the TS `rowMap`: see the module comment.
    registered_keys: Vec<Option<ClearanceKey>>,
    registered_point_indices: Vec<Option<usize>>,
    forced_distance: Vec<f64>,
    forced_normals: Vec<Vec3>,
    forced_points: Vec<Vec3>,
    forced_point_index: Vec<Option<usize>>,
    forced_rows: Vec<bool>,
    query_rows: Vec<ArmPathClearance>,
    /// `None` until the first call, where the TS has `-1`.
    row_count: Option<usize>,
    qp_capacity: usize,
    hand_length: f64,
    span: f64,
    resolution: f64,
    environment_batches: usize,
    key_contract_ready: bool,
    new_forced_rows: bool,
    request_has_palm: bool,
    request_has_elbow: bool,
    roundoff_tolerance: f64,
    row_basis: [f64; DOFS * DOFS],
    mapped_seen: Vec<bool>,
    start_q: [f64; DOFS],
    #[cfg(test)]
    trace: tests::Trace,
}

/// One state to read and another to write, from the state table.
fn pair(states: &mut [PathState], read: usize, write: usize) -> (&PathState, &mut PathState) {
    assert_ne!(read, write, "a state copied onto itself");
    if read < write {
        let (head, tail) = states.split_at_mut(write);
        (&head[read], &mut tail[0])
    } else {
        let (head, tail) = states.split_at_mut(read);
        (&tail[0], &mut head[write])
    }
}

/// One component of a vector, by axis.
fn component(v: &Vec3, axis: usize) -> f64 {
    match axis {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

// arm-path.ts ArmStepSolver.solveLinear
//
// The factor and the substitution scratch are passed in, so the matrix, the right-hand side and
// the answer may be any of the solver's other buffers.
fn solve_linear(
    cholesky: &mut [f64; DOFS * DOFS],
    solve_scratch: &mut [f64; DOFS],
    matrix: &[f64; DOFS * DOFS],
    rhs: &[f64],
    out: &mut [f64],
    rhs_offset: usize,
    out_offset: usize,
) -> bool {
    cholesky.fill(0.0);
    for i in 0..DOFS {
        for j in 0..=i {
            let mut sum = matrix[i * DOFS + j];
            for k in 0..j {
                sum -= cholesky[i * DOFS + k] * cholesky[j * DOFS + k];
            }
            if i == j {
                if !(sum > 0.0 && sum.is_finite()) {
                    return false;
                }
                cholesky[i * DOFS + j] = sqrt(sum);
            } else {
                cholesky[i * DOFS + j] = sum / cholesky[j * DOFS + j];
            }
        }
    }
    for i in 0..DOFS {
        let mut sum = rhs[rhs_offset + i];
        for j in 0..i {
            sum -= cholesky[i * DOFS + j] * solve_scratch[j];
        }
        solve_scratch[i] = sum / cholesky[i * DOFS + i];
    }
    for i in (0..DOFS).rev() {
        let mut sum = solve_scratch[i];
        for j in i + 1..DOFS {
            sum -= cholesky[j * DOFS + i] * out[out_offset + j];
        }
        out[out_offset + i] = sum / cholesky[i * DOFS + i];
    }
    for i in 0..DOFS {
        if !out[out_offset + i].is_finite() {
            return false;
        }
    }
    true
}

// arm-path.ts ArmStepSolver.projectToPrimaryNullspace
fn project_to_primary_nullspace(
    row_basis: &[f64; DOFS * DOFS],
    primary_basis_count: usize,
    vector: &mut [f64],
    vector_offset: usize,
) {
    for basis_index in 0..primary_basis_count {
        let offset = basis_index * DOFS;
        let mut projection = 0.0;
        for i in 0..DOFS {
            projection += row_basis[offset + i] * vector[vector_offset + i];
        }
        for i in 0..DOFS {
            vector[vector_offset + i] -= row_basis[offset + i] * projection;
        }
    }
}

// arm-path.ts ArmStepSolver.predictedPointDisplacement
fn predicted_point_displacement(
    point_jacobian: &[f64],
    point_index: usize,
    delta: &[f64; DOFS],
) -> f64 {
    let mut x = 0.0;
    let mut y = 0.0;
    let mut z = 0.0;
    for dof in 0..DOFS {
        let offset = point_index * 3 * DOFS + dof;
        x += point_jacobian[offset] * delta[dof];
        y += point_jacobian[offset + DOFS] * delta[dof];
        z += point_jacobian[offset + 2 * DOFS] * delta[dof];
    }
    hypot3(x, y, z)
}

impl ArmStepSolver {
    // arm-path.ts ArmStepSolver.constructor
    pub fn new(
        calibration: &ArmCalibration,
        hand_geometry: &HandGeometryCalibration,
        measured_hand_length: f64,
        sweep_resolution: f64,
    ) -> ArmStepSolver {
        assert!(
            measured_hand_length > 0.0 && measured_hand_length.is_finite(),
            "measured hand length must be finite and positive"
        );
        assert!(
            sweep_resolution > 0.0 && sweep_resolution.is_finite(),
            "sweep resolution must be finite and positive"
        );
        let template_points = proxy_points(hand_geometry);
        let states = (0..STATE_COUNT)
            .map(|_| make_state(&template_points))
            .collect();
        let hand_sample = make_hand_geometry_sample(hand_geometry);
        let local_finger_points = vec![Vec3::default(); hand_sample.points.len()];
        ArmStepSolver {
            calibration: calibration.clone(),
            hand_geometry: hand_geometry.clone(),
            template_points,
            states,
            prepared_sweep_fractions: [0.0; MAX_ENVIRONMENT_BATCHES],
            prepared_sweep_count: 0,
            reserved_sweep_fractions: [0.0; MAX_ENVIRONMENT_BATCHES],
            reserved_sweep_count: 0,
            has_certified_progress: false,
            current_is_certified: true,
            resolved_bounds: ResolvedBounds::default(),
            hand_sample,
            local_finger_points,
            target_wrist: Vec3::default(),
            target_hand: Vec3::default(),
            target_palm: Vec3::default(),
            target_elbow: Vec3::default(),
            target_landmarks: [0.0; LANDMARKS * DIRECTION_COMPONENTS],
            residual: [0.0; LANDMARKS * DIRECTION_COMPONENTS],
            pole_gradient: [0.0; 2],
            pole_ray: 0.0,
            jacobian: [0.0; LANDMARKS * DIRECTION_COMPONENTS * DOFS],
            elbow_jacobian: [0.0; DIRECTION_COMPONENTS * DOFS],
            projected_elbow_jacobian: [0.0; DIRECTION_COMPONENTS * DOFS],
            secondary_vector: [0.0; DOFS],
            comfort_row: [0.0; DOFS],
            point_jacobian: Vec::new(),
            trial_q: [0.0; DOFS],
            normal_matrix: [0.0; DOFS * DOFS],
            hessian: [0.0; DOFS * DOFS],
            cholesky: [0.0; DOFS * DOFS],
            right_hand: [0.0; DOFS],
            solved: [0.0; DOFS],
            solve_scratch: [0.0; DOFS],
            qp_delta: [0.0; DOFS],
            primary_delta: [0.0; DOFS],
            primary_basis_count: 0,
            primary_rank_threshold: 0.0,
            qp_a: Vec::new(),
            qp_b: Vec::new(),
            qp_z: Vec::new(),
            qp_lambda: Vec::new(),
            qp_scratch: make_qp_scratch(),
            last_qp_result: None,
            last_step_temporal: false,
            registered_keys: Vec::new(),
            registered_point_indices: Vec::new(),
            forced_distance: Vec::new(),
            forced_normals: Vec::new(),
            forced_points: Vec::new(),
            forced_point_index: Vec::new(),
            forced_rows: Vec::new(),
            query_rows: Vec::new(),
            row_count: None,
            qp_capacity: 0,
            hand_length: measured_hand_length,
            span: 0.0,
            resolution: sweep_resolution,
            environment_batches: 0,
            key_contract_ready: false,
            new_forced_rows: false,
            request_has_palm: false,
            request_has_elbow: false,
            roundoff_tolerance: 0.0,
            row_basis: [0.0; DOFS * DOFS],
            mapped_seen: Vec::new(),
            start_q: [0.0; DOFS],
            #[cfg(test)]
            trace: tests::Trace::default(),
        }
    }

    // arm-path.ts ArmStepSolver.plan
    //
    // Plan one bounded move. The caller owns and commits the returned q; this
    // method has no pose history and never changes the request, bounds or context.
    pub fn plan<'o>(
        &mut self,
        request: &ArmPathRequest,
        start: &[f64; DOFS],
        context: &ArmForwardContext,
        bounds: &ArmPathBounds,
        environment: &mut dyn ArmPathEnvironment,
        out: &'o mut ArmPathPlanOutput,
    ) -> &'o mut ArmPathPlanOutput {
        Self::reset_output(out);
        self.reset_search_scratch();
        #[cfg(test)]
        {
            self.trace.iteration = 0;
        }
        if !create_bounds(&self.calibration, bounds, &mut self.resolved_bounds)
            || out.clearances.len() != environment.row_count()
            || out.points.len() != self.template_points.len()
            || !Self::valid_request(request)
            || !valid_context(context)
        {
            out.status = ArmPathStatus::Blocked;
            Self::copy_safe_start(out, start);
            return out;
        }
        let resolved = self.resolved_bounds;
        if self.row_count != Some(environment.row_count()) {
            self.prepare_rows(environment.row_count());
        }
        self.span = context.upper_length + context.lower_length + self.hand_length;
        if !self.span.is_finite() || self.span <= 0.0 {
            Self::copy_safe_start(out, start);
            return out;
        }
        self.roundoff_tolerance = 64.0 * f64::EPSILON * js_max(1.0, self.span);
        self.request_has_palm = request.palm.is_some();
        self.request_has_elbow = request.elbow.is_some();
        self.target_wrist.copy(&request.wrist);
        self.target_hand.copy(&request.hand).normalize();
        self.target_palm.set(0.0, 0.0, 0.0);
        if let Some(palm) = &request.palm {
            let along = -palm.dot(&self.target_hand);
            self.target_palm
                .copy(palm)
                .add_scaled_vector(&self.target_hand, along);
            if self.target_palm.length_sq() < 1e-12 {
                out.status = ArmPathStatus::Blocked;
                Self::copy_safe_start(out, start);
                return out;
            }
            self.target_palm.normalize();
        }
        if let Some(elbow) = &request.elbow {
            self.target_elbow.copy(elbow);
        }
        self.start_q = *start;
        sample_hand_geometry(
            &self.hand_geometry,
            &request.curls,
            &request.spread,
            &mut self.hand_sample,
        );
        for i in 0..self.hand_sample.points.len() {
            self.local_finger_points[i].copy(&self.hand_sample.points[i].position);
        }
        for i in 0..DOFS {
            if !start[i].is_finite() || start[i] < resolved.lower[i] || start[i] > resolved.upper[i]
            {
                out.status = ArmPathStatus::Blocked;
                Self::copy_safe_start(out, start);
                return out;
            }
            self.states[CURRENT].q[i] = start[i];
        }
        self.fill_target_landmarks();
        if !self.evaluate_geometry(CURRENT, context, &resolved) {
            out.status = ArmPathStatus::Blocked;
            Self::copy_safe_start(out, start);
            return out;
        }
        if !self.sample_clearances(CURRENT, environment, MAX_ENVIRONMENT_BATCHES) {
            out.status = ArmPathStatus::Blocked;
            Self::copy_safe_start(out, start);
            return out;
        }
        self.measure_state(CURRENT);
        if self.states[CURRENT].max_violation > self.roundoff_tolerance {
            // A moving environment can push into a clear goal. Push it clear first;
            // like restoreEndpoint, the chord from the start to the cleared pose is
            // not swept, and the push neither counts as progress nor as iterations.
            self.copy_state(CURRENT, ORIGINAL_START);
            self.push_clear(context, &resolved, environment);
            if self.states[CURRENT].max_violation > self.roundoff_tolerance {
                self.copy_to_output(ORIGINAL_START, out, ArmPathStatus::Blocked);
                return out;
            }
        }
        self.copy_state(CURRENT, ORIGINAL_START);
        self.copy_state(CURRENT, CERTIFIED_CHECKPOINT);

        if self.is_settled(CURRENT) {
            self.copy_to_output(CURRENT, out, ArmPathStatus::Settled);
            return out;
        }

        let mut damping_scale = 1.0;
        // Signals for the status: an accepted gauge move, a temporal row under an
        // accepted step, and whether the last iteration's exact QP step was spent.
        let mut gauge_accepted = false;
        let mut temporal_accepted = false;
        let mut last_qp_optimal = false;
        let mut last_step_spent = false;
        for iteration in 0..MAX_ITERATIONS {
            out.iterations = iteration + 1;
            #[cfg(test)]
            {
                self.trace.iteration = iteration + 1;
            }
            self.new_forced_rows = false;
            last_qp_optimal = false;
            last_step_spent = false;
            if !self.linearize(CURRENT, context, &resolved) {
                if !self.certify_current(context, &resolved, environment)
                    && self.new_forced_rows
                    && iteration + 1 < MAX_ITERATIONS
                    && self.environment_batches < MAX_ENVIRONMENT_BATCHES
                {
                    damping_scale *= 10.0;
                    continue;
                }
                break;
            }
            let mut accepted_this_iteration = false;
            let mut line_evaluated = false;
            let mut line_only_better = true;
            let mut step_temporal = false;
            let mut predicted_descent = f64::INFINITY;
            let mut qp_attempts = 0;
            let mut line_candidates = 0;
            let mut damping = self.initial_damping() * damping_scale;

            let primary_settled = self.is_primary_settled(CURRENT);
            let pole_plane = if primary_settled {
                None
            } else {
                self.pole_gauge_proposal(CURRENT, context, &resolved)
            };
            if let Some(pole_plane) = pole_plane {
                let line = line_candidates;
                line_candidates += 1;
                self.trial_q = self.states[CURRENT].q;
                self.trial_q[0] = pole_plane;
                self.states[CANDIDATE].q = self.trial_q;
                line_evaluated = true;
                if !self.evaluate_plan_candidate(context, &resolved, environment, line) {
                    line_only_better = false;
                } else if self.better_pole_gauge(CANDIDATE, CURRENT, self.pole_ray) {
                    self.accept_plan_candidate(&*environment);
                    #[cfg(test)]
                    {
                        self.trace.gauge_moves += 1;
                    }
                    accepted_this_iteration = true;
                    gauge_accepted = true;
                    damping_scale = 1.0;
                }
            }
            if !accepted_this_iteration {
                let mut primary_available = primary_settled;
                self.primary_delta.fill(0.0);
                while !primary_available
                    && qp_attempts < MAX_LINE_SEARCHES
                    && line_candidates < MAX_LINE_SEARCHES
                    && self.environment_batches < MAX_ENVIRONMENT_BATCHES
                {
                    self.build_hessian(damping);
                    qp_attempts += 1;
                    if !solve_linear(
                        &mut self.cholesky,
                        &mut self.solve_scratch,
                        &self.hessian,
                        &self.right_hand,
                        &mut self.solved,
                        0,
                        0,
                    ) {
                        damping *= 10.0;
                        continue;
                    }
                    let unconstrained = self.solved;
                    let stepped =
                        self.make_constrained_step(CURRENT, &resolved, &unconstrained, true, false);
                    last_qp_optimal = self.last_qp_result == Some(QpResult::Optimal);
                    if !stepped {
                        // Feasibility does not depend on damping, so a larger one cannot help.
                        if self.last_qp_result == Some(QpResult::Infeasible) {
                            break;
                        }
                        damping *= 10.0;
                        continue;
                    }
                    self.primary_delta = self.qp_delta;
                    step_temporal = self.last_step_temporal;
                    predicted_descent = self.predicted_descent(&self.primary_delta);
                    primary_available = true;
                }
                if primary_available {
                    let mut secondary = false;
                    // The TS counts this attempt too, but nothing reads the count after it.
                    if self.request_has_elbow && qp_attempts < MAX_LINE_SEARCHES {
                        secondary = self.make_secondary_step(CURRENT, &resolved);
                        // The elbow step rides on the primary one; its temporal rows bind the move too.
                        if secondary && self.last_step_temporal {
                            step_temporal = true;
                        }
                    }
                    if !secondary {
                        self.qp_delta = self.primary_delta;
                    }
                    // A successful but tiny primary step can still permit useful elbow motion.
                    if Self::step_norm(&self.qp_delta) >= 1e-10 {
                        // A successful QP owns the remaining dyadic line sequence for this GN iteration.
                        while line_candidates < MAX_LINE_SEARCHES {
                            let line = line_candidates;
                            line_candidates += 1;
                            let alpha = halvings(line);
                            line_evaluated = true;
                            if !(self.write_hierarchy_candidate(
                                CURRENT, context, &resolved, alpha, secondary,
                            ) && self.evaluate_plan_candidate(
                                context,
                                &resolved,
                                environment,
                                line,
                            )) {
                                line_only_better = false;
                                continue;
                            }
                            if !self.better(CANDIDATE, CURRENT) {
                                continue;
                            }
                            self.accept_plan_candidate(&*environment);
                            #[cfg(test)]
                            {
                                self.trace.accepted_lines[line] += 1;
                            }
                            accepted_this_iteration = true;
                            if step_temporal {
                                temporal_accepted = true;
                            }
                            damping_scale = 1.0;
                            break;
                        }
                    }
                }
            }

            // An exact step that is zero, or whose every line candidate lost only on
            // the objective with a model descent below the tolerance, is spent.
            last_step_spent = last_qp_optimal
                && !accepted_this_iteration
                && (Self::step_norm(&self.primary_delta) < 1e-10
                    || (line_evaluated
                        && line_only_better
                        && predicted_descent
                            <= Self::lexical_tolerance(self.states[CURRENT].primary_error)));

            let stopping = self.is_settled(CURRENT)
                || !(accepted_this_iteration || self.new_forced_rows)
                || iteration + 1 == MAX_ITERATIONS
                || self.environment_batches >= MAX_ENVIRONMENT_BATCHES;
            if stopping {
                if !self.certify_current(context, &resolved, environment)
                    && self.new_forced_rows
                    && iteration + 1 < MAX_ITERATIONS
                    && self.environment_batches < MAX_ENVIRONMENT_BATCHES
                {
                    damping_scale *= 10.0;
                    continue;
                }
                break;
            }
            if !accepted_this_iteration {
                damping_scale *= 10.0;
            }
        }

        let accepted = self.has_certified_progress;
        let negligible = self.states[ORIGINAL_START].primary_error
            - self.states[CURRENT].primary_error
            <= STATIONARY_FRACTION * self.states[ORIGINAL_START].primary_error;
        // The two stationary cases stay apart, as the TS states them.
        #[allow(clippy::if_same_then_else)]
        let status = if self.is_primary_settled(CURRENT) {
            ArmPathStatus::Settled
        } else if gauge_accepted {
            ArmPathStatus::Progress
        } else if last_qp_optimal && !accepted && last_step_spent {
            ArmPathStatus::Stationary
        } else if last_qp_optimal && accepted && negligible && !temporal_accepted {
            ArmPathStatus::Stationary
        } else if accepted {
            ArmPathStatus::Progress
        } else {
            ArmPathStatus::Blocked
        };
        self.copy_to_output(CURRENT, out, status);
        out
    }

    // arm-path.ts ArmStepSolver.evaluatePlanCandidate
    //
    // Keep the first improving move fully certified, including swept-row feedback.
    // Later GN endpoints share one reserved original-start certificate instead of
    // paying for overlapping chords after every improvement. Geometry preflight
    // is query-free; a rejected endpoint must leave the current reservation intact.
    fn evaluate_plan_candidate(
        &mut self,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
        environment: &mut dyn ArmPathEnvironment,
        line: usize,
    ) -> bool {
        #[cfg(test)]
        {
            self.trace.candidates[self.trace.iteration] += 1;
        }
        if !self.evaluate_geometry(CANDIDATE, context, bounds) {
            return false;
        }
        self.prepared_sweep_count = 0;
        let speculative = self.has_certified_progress && environment.row_count() > 0;
        let ceiling = if speculative {
            MAX_ENVIRONMENT_BATCHES
        } else {
            self.line_trial_query_ceiling(line)
        };
        let budget = ceiling as isize - self.environment_batches as isize;
        if environment.row_count() > 0 {
            if self.minimum_sweep_batches(ORIGINAL_START, CANDIDATE) > budget as f64 {
                return false;
            }
            if !self.prepare_sweep(ORIGINAL_START, CANDIDATE, context, bounds, budget) {
                return false;
            }
            // The endpoint costs one query even if it is rejected. Preserve enough
            // queries to certify either the old current or this candidate afterwards.
            if speculative
                && self.environment_batches
                    + 1
                    + self.reserved_sweep_count.max(self.prepared_sweep_count)
                    > MAX_ENVIRONMENT_BATCHES
            {
                return false;
            }
        }
        if !self.sample_clearances(CANDIDATE, environment, ceiling) {
            return false;
        }
        self.measure_state(CANDIDATE);
        if self.states[CANDIDATE].max_violation > self.roundoff_tolerance {
            self.remember_failed_rows(CANDIDATE);
            return false;
        }
        speculative
            || self.validate_prepared_sweep(CANDIDATE, context, bounds, environment, ceiling)
    }

    // arm-path.ts ArmStepSolver.acceptPlanCandidate
    fn accept_plan_candidate(&mut self, environment: &dyn ArmPathEnvironment) {
        self.copy_state(CANDIDATE, CURRENT);
        if !self.has_certified_progress || environment.row_count() == 0 {
            self.copy_state(CURRENT, CERTIFIED_CHECKPOINT);
            self.has_certified_progress = true;
            self.current_is_certified = true;
            self.reserved_sweep_count = 0;
        } else {
            // Even a zero-lift gauge move changes the q chord that will be emitted.
            // Its certificate cannot be inherited from equal endpoint FK alone.
            self.current_is_certified = false;
            self.reserved_sweep_count = self.prepared_sweep_count;
            let n = self.prepared_sweep_count;
            self.reserved_sweep_fractions[..n].copy_from_slice(&self.prepared_sweep_fractions[..n]);
        }
    }

    // arm-path.ts ArmStepSolver.certifyCurrent
    //
    // Certify before any exit; failed speculative work can only expose the checkpoint.
    fn certify_current(
        &mut self,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
        environment: &mut dyn ArmPathEnvironment,
    ) -> bool {
        if self.current_is_certified {
            return true;
        }
        #[cfg(test)]
        let observed = tests::Certificate::before(self);
        self.prepared_sweep_count = self.reserved_sweep_count;
        let n = self.reserved_sweep_count;
        self.prepared_sweep_fractions[..n].copy_from_slice(&self.reserved_sweep_fractions[..n]);
        let certified = self.validate_prepared_sweep(
            CURRENT,
            context,
            bounds,
            environment,
            MAX_ENVIRONMENT_BATCHES,
        );
        self.reserved_sweep_count = 0;
        self.current_is_certified = true;
        if certified {
            self.copy_state(CURRENT, CERTIFIED_CHECKPOINT);
        } else {
            self.copy_state(CERTIFIED_CHECKPOINT, CURRENT);
        }
        #[cfg(test)]
        {
            observed.after(self, certified);
        }
        certified
    }

    // arm-path.ts ArmStepSolver.restoreEndpoint
    //
    // Restore only the requested endpoint after the context or finger shape changed.
    // The caller must certify any bridge from the previously committed pose.
    pub fn restore_endpoint(
        &mut self,
        request: &ArmPathRequest,
        start: &[f64; DOFS],
        context: &ArmForwardContext,
        bounds: &ArmPathBounds,
        environment: &mut dyn ArmPathEnvironment,
        out: &mut ArmPathPlanOutput,
    ) -> bool {
        Self::reset_output(out);
        self.reset_search_scratch();
        #[cfg(test)]
        {
            self.trace.iteration = 0;
        }
        if !create_bounds(&self.calibration, bounds, &mut self.resolved_bounds)
            || out.clearances.len() != environment.row_count()
            || out.points.len() != self.template_points.len()
            || !Self::valid_request(request)
            || !valid_context(context)
        {
            Self::copy_safe_start(out, start);
            return false;
        }

        let resolved = self.resolved_bounds;
        if self.row_count != Some(environment.row_count()) {
            self.prepare_rows(environment.row_count());
        }
        self.registered_point_indices.fill(None);
        self.span = context.upper_length + context.lower_length + self.hand_length;
        if !self.span.is_finite() || self.span <= 0.0 {
            Self::copy_safe_start(out, start);
            return false;
        }
        self.roundoff_tolerance = 64.0 * f64::EPSILON * js_max(1.0, self.span);
        self.request_has_palm = request.palm.is_some();
        self.request_has_elbow = request.elbow.is_some();
        self.target_wrist.copy(&request.wrist);
        self.target_hand.copy(&request.hand).normalize();
        self.target_palm.set(0.0, 0.0, 0.0);
        if let Some(palm) = &request.palm {
            let along = -palm.dot(&self.target_hand);
            self.target_palm
                .copy(palm)
                .add_scaled_vector(&self.target_hand, along);
            if self.target_palm.length_sq() < 1e-12 {
                Self::copy_safe_start(out, start);
                return false;
            }
            self.target_palm.normalize();
        }
        if let Some(elbow) = &request.elbow {
            self.target_elbow.copy(elbow);
        }
        self.start_q = *start;
        sample_hand_geometry(
            &self.hand_geometry,
            &request.curls,
            &request.spread,
            &mut self.hand_sample,
        );
        for i in 0..self.hand_sample.points.len() {
            self.local_finger_points[i].copy(&self.hand_sample.points[i].position);
        }
        for i in 0..DOFS {
            if !start[i].is_finite() || start[i] < resolved.lower[i] || start[i] > resolved.upper[i]
            {
                Self::copy_safe_start(out, start);
                return false;
            }
            self.states[CURRENT].q[i] = start[i];
        }
        self.fill_target_landmarks();
        if !(self.evaluate_geometry(CURRENT, context, &resolved)
            && self.sample_clearances(CURRENT, environment, MAX_ENVIRONMENT_BATCHES))
        {
            Self::copy_safe_start(out, start);
            out.environment_batches = self.environment_batches;
            return false;
        }
        self.measure_state(CURRENT);
        if self.states[CURRENT].max_violation <= self.roundoff_tolerance {
            let status = if self.is_settled(CURRENT) {
                ArmPathStatus::Settled
            } else {
                ArmPathStatus::Progress
            };
            self.copy_to_output(CURRENT, out, status);
            return true;
        }
        let iterations = self.push_clear(context, &resolved, environment);
        if self.states[CURRENT].max_violation <= self.roundoff_tolerance {
            let status = if self.is_settled(CURRENT) {
                ArmPathStatus::Settled
            } else {
                ArmPathStatus::Progress
            };
            self.copy_to_output(CURRENT, out, status);
            out.iterations = iterations;
            return true;
        }

        Self::copy_safe_start(out, start);
        out.status = ArmPathStatus::Blocked;
        out.position_error = f64::INFINITY;
        out.orientation_error = f64::INFINITY;
        out.secondary_error = f64::INFINITY;
        out.max_violation = f64::INFINITY;
        out.iterations = iterations;
        out.environment_batches = self.environment_batches;
        false
    }

    // arm-path.ts ArmStepSolver.pushClear
    //
    // Penetration-only GN on `current` until it is clear. Returns the iterations
    // used; the caller reads success off `current.maxViolation`.
    fn push_clear(
        &mut self,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
        environment: &mut dyn ArmPathEnvironment,
    ) -> usize {
        #[cfg(test)]
        {
            self.trace.push_clears += 1;
        }
        let mut used = 0;
        let mut reach = 0.0;
        for iteration in 0..MAX_ITERATIONS {
            used = iteration + 1;
            if !self.linearize_penetration(CURRENT, context, bounds, reach) {
                break;
            }
            let mut qp_attempts = 0;
            let mut line_candidates = 0;
            let mut damping = self.initial_damping();
            let mut accepted = false;
            while qp_attempts < MAX_LINE_SEARCHES
                && line_candidates < MAX_LINE_SEARCHES
                && self.environment_batches < MAX_ENVIRONMENT_BATCHES
            {
                self.build_hessian(damping);
                qp_attempts += 1;
                if !solve_linear(
                    &mut self.cholesky,
                    &mut self.solve_scratch,
                    &self.hessian,
                    &self.right_hand,
                    &mut self.solved,
                    0,
                    0,
                ) {
                    damping *= 10.0;
                    continue;
                }
                let unconstrained = self.solved;
                if !self.make_constrained_step(CURRENT, bounds, &unconstrained, false, false) {
                    if self.last_qp_result == Some(QpResult::Infeasible) {
                        break;
                    }
                    damping *= 10.0;
                    continue;
                }
                if Self::step_norm(&self.qp_delta) < 1e-10 {
                    break;
                }

                while line_candidates < MAX_LINE_SEARCHES {
                    let line = line_candidates;
                    line_candidates += 1;
                    let alpha = halvings(line);
                    let (q, delta) = (self.states[CURRENT].q, self.qp_delta);
                    if !self.write_bounded_trial(&q, &delta, alpha, bounds) {
                        continue;
                    }
                    self.states[CANDIDATE].q = self.trial_q;
                    if !self.evaluate_geometry(CANDIDATE, context, bounds) {
                        continue;
                    }
                    if !self.sample_clearances(CANDIDATE, environment, MAX_ENVIRONMENT_BATCHES) {
                        break;
                    }
                    self.measure_state(CANDIDATE);
                    if !self.improves_penetration(CANDIDATE, CURRENT) {
                        continue;
                    }

                    // A step that gained only a share of its aim aims that much further next.
                    let before = self.states[CURRENT].max_violation;
                    let aimed = before + js_max(RESTORE_MARGIN, before * reach);
                    let share = (before - self.states[CANDIDATE].max_violation) / aimed;
                    reach = if share > 0.0 && share < 1.0 {
                        js_min(RESTORE_REACH_LIMIT, RESTORE_OVERSHOOT * (1.0 / share - 1.0))
                    } else {
                        0.0
                    };
                    self.copy_state(CANDIDATE, CURRENT);
                    accepted = true;
                    if self.states[CURRENT].max_violation <= self.roundoff_tolerance {
                        return used;
                    }
                    break;
                }
                // A successful QP owns the remaining endpoint line sequence for this iteration.
                break;
            }
            if !accepted {
                break;
            }
        }
        used
    }

    // arm-path.ts ArmStepSolver.resetOutput
    //
    // The forward result's default is the TS reset: zero vectors and identity rotations.
    fn reset_output(out: &mut ArmPathPlanOutput) {
        out.q.fill(0.0);
        configuration_from_q(&out.q, &mut out.configuration);
        out.forward = ArmForwardResult::default();
        for path_point in &mut out.points {
            path_point.position.set(0.0, 0.0, 0.0);
        }
        for row in &mut out.clearances {
            *row = ArmPathClearance::default();
        }
        out.status = ArmPathStatus::Blocked;
        out.position_error = f64::INFINITY;
        out.orientation_error = f64::INFINITY;
        out.secondary_error = f64::INFINITY;
        out.max_violation = f64::INFINITY;
        out.iterations = 0;
        out.environment_batches = 0;
    }

    // arm-path.ts ArmStepSolver.resetSearchScratch
    fn reset_search_scratch(&mut self) {
        self.environment_batches = 0;
        self.prepared_sweep_count = 0;
        self.reserved_sweep_count = 0;
        self.has_certified_progress = false;
        self.current_is_certified = true;
        self.key_contract_ready = false;
        self.new_forced_rows = false;
        self.registered_point_indices.fill(None);
        // Probes and the other sweep states only evaluate geometry; their rows stay neutral.
        for state in CLEARANCE_STATES {
            for row in &mut self.states[state].clearances {
                *row = ArmPathClearance::default();
            }
        }
        // Inactive payloads are never read; rememberFailedRows overwrites every field.
        self.forced_rows.fill(false);
    }

    // arm-path.ts ArmStepSolver.copySafeStart
    fn copy_safe_start(out: &mut ArmPathPlanOutput, start: &[f64; DOFS]) {
        if !start.iter().all(|v| v.is_finite()) {
            return;
        }
        out.q = *start;
        configuration_from_q(&out.q, &mut out.configuration);
    }

    // arm-path.ts ArmStepSolver.validRequest
    fn valid_request(request: &ArmPathRequest) -> bool {
        finite_vector(&request.wrist)
            && finite_vector(&request.hand)
            && request.hand.length_sq() > 1e-12
            && request.palm.as_ref().is_none_or(finite_vector)
            && request.elbow.as_ref().is_none_or(finite_vector)
            && finite_spec(&request.curls)
            && finite_spec(&request.spread)
    }

    // arm-path.ts ArmStepSolver.prepareRows
    fn prepare_rows(&mut self, count: usize) {
        #[cfg(test)]
        {
            self.trace.row_layouts += 1;
        }
        self.row_count = Some(count);
        self.query_rows = clone_rows(count);
        for state in &mut self.states {
            state.clearances = clone_rows(count);
        }
        self.forced_distance = vec![f64::INFINITY; count];
        self.forced_normals = vec![Vec3::default(); count];
        self.forced_points = vec![Vec3::default(); count];
        self.forced_point_index = vec![None; count];
        self.forced_rows = vec![false; count];
        let max_points = self.template_points.len();
        self.point_jacobian = vec![0.0; max_points * DIRECTION_COMPONENTS * DOFS];
        self.mapped_seen = vec![false; count];
        self.registered_keys = vec![None; count];
        self.registered_point_indices = vec![None; count];
        self.qp_capacity = count + 2 * DOFS;
        self.qp_a = vec![0.0; self.qp_capacity * DOFS];
        self.qp_b = vec![0.0; self.qp_capacity];
        self.qp_z = vec![0.0; self.qp_capacity * DOFS];
        self.qp_lambda = vec![0.0; self.qp_capacity];
    }

    // arm-path.ts ArmStepSolver.withinBounds
    fn within_bounds(q: &[f64; DOFS], bounds: &ResolvedBounds) -> bool {
        for i in 0..DOFS {
            if !q[i].is_finite() || q[i] < bounds.lower[i] || q[i] > bounds.upper[i] {
                return false;
            }
        }
        true
    }

    // arm-path.ts ArmStepSolver.writeBoundedTrial
    fn write_bounded_trial(
        &mut self,
        start: &[f64; DOFS],
        delta: &[f64; DOFS],
        alpha: f64,
        bounds: &ResolvedBounds,
    ) -> bool {
        for dof in 0..DOFS {
            let raw = start[dof] + alpha * delta[dof];
            if !raw.is_finite() {
                return false;
            }
            let bounded = js_max(bounds.lower[dof], js_min(bounds.upper[dof], raw));
            if (bounded - raw).abs() > CONSTRAINT_EPSILON {
                return false;
            }
            self.trial_q[dof] = bounded;
        }
        Self::within_bounds(&self.trial_q, bounds)
    }

    // arm-path.ts ArmStepSolver.fillTargetLandmarks
    fn fill_target_landmarks(&mut self) {
        let h = self.target_hand;
        self.target_landmarks[0] = self.target_wrist.x;
        self.target_landmarks[1] = self.target_wrist.y;
        self.target_landmarks[2] = self.target_wrist.z;
        self.target_landmarks[3] = self.target_wrist.x + self.hand_length * h.x;
        self.target_landmarks[4] = self.target_wrist.y + self.hand_length * h.y;
        self.target_landmarks[5] = self.target_wrist.z + self.hand_length * h.z;
        if self.request_has_palm {
            self.target_landmarks[6] = self.target_wrist.x + self.hand_length * self.target_palm.x;
            self.target_landmarks[7] = self.target_wrist.y + self.hand_length * self.target_palm.y;
            self.target_landmarks[8] = self.target_wrist.z + self.hand_length * self.target_palm.z;
        }
    }

    // arm-path.ts ArmStepSolver.evaluateGeometry
    fn evaluate_geometry(
        &mut self,
        state: usize,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
    ) -> bool {
        let s = &mut self.states[state];
        if !Self::within_bounds(&s.q, bounds) {
            return false;
        }
        configuration_from_q(&s.q, &mut s.configuration);
        forward_arm(&s.configuration, &self.calibration, context, &mut s.forward);
        if !valid_forward(&s.forward) {
            return false;
        }
        let samples = TORSO_SAMPLES as f64;
        let mut cursor = 0;
        let span = context.upper_length * (1.0 - TORSO_ARM_START);
        for i in 0..=TORSO_SAMPLES {
            s.points[cursor]
                .position
                .copy(&context.shoulder)
                .add_scaled_vector(
                    &s.forward.u,
                    context.upper_length * TORSO_ARM_START + (span * i as f64) / samples,
                );
            cursor += 1;
        }
        for i in 1..=TORSO_SAMPLES {
            s.points[cursor]
                .position
                .copy(&s.forward.elbow)
                .add_scaled_vector(&s.forward.l, (context.lower_length * i as f64) / samples);
            cursor += 1;
        }
        for i in 1..=TORSO_SAMPLES {
            s.points[cursor]
                .position
                .copy(&s.forward.wrist)
                .add_scaled_vector(
                    &s.forward.h,
                    (self.hand_length * HAND_CONTACT * i as f64) / samples,
                );
            cursor += 1;
        }
        for i in 0..self.local_finger_points.len() {
            s.points[cursor]
                .position
                .copy(&self.local_finger_points[i])
                .apply_quaternion(&s.forward.hand_world)
                .add(&s.forward.wrist);
            cursor += 1;
        }
        if cursor != s.points.len() {
            return false;
        }
        s.points.iter().all(|p| finite_vector(&p.position))
    }

    // arm-path.ts ArmStepSolver.sampleClearances
    fn sample_clearances(
        &mut self,
        state: usize,
        environment: &mut dyn ArmPathEnvironment,
        query_ceiling: usize,
    ) -> bool {
        if environment.row_count() == 0 {
            return true;
        }
        if self.environment_batches >= query_ceiling.min(MAX_ENVIRONMENT_BATCHES) {
            return false;
        }
        for row in &mut self.query_rows {
            *row = ArmPathClearance::default();
        }
        environment.sample(&self.states[state].points, &mut self.query_rows);
        self.environment_batches += 1;
        let points = self.states[state].points.len();
        if !self.key_contract_ready {
            // Register every key before validating row values, preserving rejection order.
            for i in 0..self.query_rows.len() {
                let row = &self.query_rows[i];
                assert!(
                    row.key.is_some()
                        && row.point_index.is_some_and(|p| p < points)
                        && !self.registered_keys[..i].contains(&row.key),
                    "clearance rows need unique stable keys and valid point indices"
                );
                self.registered_keys[i] = row.key;
                self.registered_point_indices[i] = row.point_index;
            }
            self.key_contract_ready = true;
        }
        self.mapped_seen.fill(false);
        for slot in 0..self.query_rows.len() {
            let row = self.query_rows[slot];
            let index = if self.registered_keys[slot] == row.key {
                Some(slot)
            } else {
                self.registered_keys.iter().position(|k| *k == row.key)
            };
            let index = match index {
                Some(index) if !self.mapped_seen[index] => index,
                _ => panic!("clearance row keys must stay stable and unique across samples"),
            };
            assert!(
                self.registered_point_indices[index] == row.point_index,
                "clearance key changed its stable point index"
            );
            self.mapped_seen[index] = true;
            let canonical = self.states[state].clearances.get_mut(index);
            let canonical = match canonical {
                Some(c) if c.point_index.is_none() || c.point_index == row.point_index => c,
                _ => panic!("clearance key changed its stable point index"),
            };
            if canonical.point_index.is_none() {
                canonical.point_index = row.point_index;
            }
            canonical.key = row.key;
            canonical.valid = row.valid;
            canonical.distance = row.distance;
            canonical.normal.copy(&row.normal);
            assert!(
                !(row.valid
                    && (!(row.distance.is_finite() && finite_vector(&row.normal))
                        || row.normal.length_sq() < 1e-12)),
                "valid clearance rows need a finite distance and nonzero finite normal"
            );
        }
        true
    }

    // arm-path.ts ArmStepSolver.measureState
    fn measure_state(&mut self, state: usize) {
        let mut sum = 0.0;
        let landmark_count = if self.request_has_palm {
            LANDMARKS
        } else {
            LANDMARKS - 1
        };
        let s = &self.states[state];
        for landmark in 0..landmark_count {
            let wrist = &s.forward.wrist;
            for axis in 0..DIRECTION_COMPONENTS {
                let wrist_component = component(wrist, axis);
                let direction = if landmark == 1 {
                    &s.forward.h
                } else {
                    &s.forward.palm
                };
                let value = if landmark == 0 {
                    wrist_component
                } else {
                    wrist_component + self.hand_length * component(direction, axis)
                };
                let error = (self.target_landmarks[landmark * 3 + axis] - value) / self.span;
                self.residual[landmark * 3 + axis] = error;
                sum += error * error;
            }
        }
        let position_error = sqrt(sum) * self.span;
        let orientation_error = self.orientation_error(&s.forward);
        let secondary_error = if self.request_has_elbow {
            let dx = (self.target_elbow.x - s.forward.elbow.x) / self.span;
            let dy = (self.target_elbow.y - s.forward.elbow.y) / self.span;
            let dz = (self.target_elbow.z - s.forward.elbow.z) / self.span;
            let excess = self.deviation_excess(s.q[6]);
            dx * dx + dy * dy + dz * dz + DEVIATION_COMFORT_WEIGHT * excess * excess
        } else {
            0.0
        };
        let mut violation: f64 = 0.0;
        let mut penetration_square_sum = 0.0;
        for clearance in &s.clearances {
            if clearance.valid && clearance.distance < 0.0 {
                violation = js_max(violation, -clearance.distance);
                let normalized = clearance.distance / self.span;
                penetration_square_sum += normalized * normalized;
            }
        }
        let s = &mut self.states[state];
        s.primary_error = sum;
        s.position_error = position_error;
        s.orientation_error = orientation_error;
        s.secondary_error = secondary_error;
        s.max_violation = js_max(0.0, violation);
        s.penetration_square_sum = penetration_square_sum;
    }

    // arm-path.ts ArmStepSolver.orientationError
    fn orientation_error(&self, forward_result: &ArmForwardResult) -> f64 {
        let hand_dot = clamp(forward_result.h.dot(&self.target_hand), -1.0, 1.0);
        let mut error = acos(hand_dot);
        if self.request_has_palm {
            let palm_dot = clamp(forward_result.palm.dot(&self.target_palm), -1.0, 1.0);
            error = js_max(error, acos(palm_dot));
        }
        error
    }

    // arm-path.ts ArmStepSolver.poleGaugeProposal
    //
    // At zero elevation shoulderPlane is only a gauge. Choose a bounded plane
    // that points the next positive lift along the primary landmark descent.
    fn pole_gauge_proposal(
        &mut self,
        state: usize,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
    ) -> Option<f64> {
        let q = self.states[state].q;
        if q[1] != 0.0
            || self.right_hand[1] > 0.0
            || !(bounds.upper[0] > bounds.lower[0])
            || !(bounds.upper[1] > 0.0)
        {
            return None;
        }
        if !self.pole_primary_gradient(state, context) {
            return None;
        }
        let g_l = self.pole_gradient[0];
        let g_f = self.pole_gradient[1];
        let magnitude = hypot(&[g_l, g_f]);
        let primary_error = self.states[state].primary_error;
        if !magnitude.is_finite()
            || magnitude * DIFFERENCE_SCALE <= Self::lexical_tolerance(primary_error)
        {
            return None;
        }

        let ray = atan2(g_f, g_l);
        self.pole_ray = ray;
        let first_equivalent = ((q[0] - ray) / FULL_TURN).floor();
        let mut best = q[0];
        let mut best_alignment = f64::NEG_INFINITY;
        let mut best_movement = f64::INFINITY;
        for offset in 0..2 {
            let equivalent = ray + (first_equivalent + f64::from(offset)) * FULL_TURN;
            let target = js_max(bounds.lower[0], js_min(bounds.upper[0], equivalent));
            let alignment = cos(target - ray);
            let movement = (target - q[0]).abs();
            if alignment > best_alignment
                || (alignment == best_alignment && movement < best_movement)
            {
                best = target;
                best_alignment = alignment;
                best_movement = movement;
            }
        }
        if best == q[0]
            || best_alignment - cos(q[0] - ray) <= Self::lexical_tolerance(primary_error)
        {
            return None;
        }
        Some(best)
    }

    // arm-path.ts ArmStepSolver.polePrimaryGradient
    //
    // Four pure FK probes estimate only the primary tangent at the lift pole.
    fn pole_primary_gradient(&mut self, state: usize, context: &ArmForwardContext) -> bool {
        let half = DIFFERENCE_SCALE;
        let positive_l = self.pole_probe(state, context, 0.0, half, PROBE_PLUS);
        let negative_l = self.pole_probe(state, context, PI, half, PROBE_MINUS);
        if !(positive_l && negative_l) {
            return false;
        }
        let g_l = self.pole_derivative(half);

        let positive_f = self.pole_probe(state, context, PI / 2.0, half, PROBE_PLUS);
        let negative_f = self.pole_probe(state, context, (3.0 * PI) / 2.0, half, PROBE_MINUS);
        if !(positive_f && negative_f) {
            return false;
        }
        let g_f = self.pole_derivative(half);
        if !(g_l.is_finite() && g_f.is_finite()) {
            return false;
        }
        self.pole_gradient[0] = g_l;
        self.pole_gradient[1] = g_f;
        true
    }

    /// The TS `polePrimaryGradient`'s two identical loops: the residual-weighted central
    /// difference of the landmarks between the two probes.
    fn pole_derivative(&self, half: f64) -> f64 {
        let landmark_count = if self.request_has_palm {
            LANDMARKS
        } else {
            LANDMARKS - 1
        };
        let mut g = 0.0;
        for landmark in 0..landmark_count {
            for axis in 0..DIRECTION_COMPONENTS {
                let row = landmark * DIRECTION_COMPONENTS + axis;
                let derivative =
                    (self.landmark_component(&self.states[PROBE_PLUS].forward, landmark, axis)
                        - self.landmark_component(
                            &self.states[PROBE_MINUS].forward,
                            landmark,
                            axis,
                        ))
                        / (2.0 * half * self.span);
                g += derivative * self.residual[row];
            }
        }
        g
    }

    // arm-path.ts ArmStepSolver.poleProbe
    fn pole_probe(
        &mut self,
        state: usize,
        context: &ArmForwardContext,
        plane: f64,
        physical_elevation: f64,
        out: usize,
    ) -> bool {
        let ceiling = elevation_ceiling(plane, &self.calibration.joints.shoulder.elevation).max;
        if !(ceiling.is_finite() && ceiling > 0.0) {
            return false;
        }
        let q = self.states[state].q;
        let o = &mut self.states[out];
        o.q = q;
        o.q[0] = plane;
        o.q[1] = (PI * physical_elevation) / ceiling;
        if !o.q[1].is_finite() {
            return false;
        }
        configuration_from_q(&o.q, &mut o.configuration);
        forward_arm(&o.configuration, &self.calibration, context, &mut o.forward);
        #[cfg(test)]
        {
            let c = &self.states[out].configuration;
            self.trace
                .pole_probes
                .push((c.shoulder_plane, c.shoulder_lift));
        }
        true
    }

    // arm-path.ts ArmStepSolver.betterPoleGauge
    fn better_pole_gauge(&self, candidate: usize, current: usize, ray_plane: f64) -> bool {
        let (candidate, current) = (&self.states[candidate], &self.states[current]);
        let tolerance = Self::lexical_tolerance(current.primary_error);
        if candidate.max_violation < current.max_violation - self.roundoff_tolerance {
            return true;
        }
        if candidate.max_violation > current.max_violation + self.roundoff_tolerance {
            return false;
        }
        if candidate.primary_error < current.primary_error - tolerance {
            return true;
        }
        if candidate.primary_error > current.primary_error + tolerance {
            return false;
        }
        if candidate.secondary_error < current.secondary_error - tolerance {
            return true;
        }
        if candidate.secondary_error > current.secondary_error + tolerance {
            return false;
        }
        cos(candidate.q[0] - ray_plane) > cos(current.q[0] - ray_plane) + tolerance
    }

    // arm-path.ts ArmStepSolver.linearize
    fn linearize(
        &mut self,
        state: usize,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
    ) -> bool {
        self.measure_state(state);
        self.jacobian.fill(0.0);
        self.elbow_jacobian.fill(0.0);
        self.point_jacobian.fill(0.0);
        let q = self.states[state].q;
        let landmark_count = if self.request_has_palm {
            LANDMARKS
        } else {
            LANDMARKS - 1
        };
        for dof in 0..DOFS {
            let h = DIFFERENCE_SCALE * js_max(1.0, q[dof].abs());
            let can_minus = q[dof] - h >= bounds.lower[dof];
            let can_plus = q[dof] + h <= bounds.upper[dof];
            if !(can_minus || can_plus) {
                continue;
            }
            let use_minus = can_minus;
            let use_plus = can_plus;
            let low_q = if use_minus { q[dof] - h } else { q[dof] };
            let high_q = if use_plus { q[dof] + h } else { q[dof] };
            if high_q == low_q {
                continue;
            }
            self.states[PROBE_MINUS].q = q;
            self.states[PROBE_PLUS].q = q;
            self.states[PROBE_MINUS].q[dof] = low_q;
            self.states[PROBE_PLUS].q[dof] = high_q;
            if !self.evaluate_geometry(PROBE_MINUS, context, bounds) {
                continue;
            }
            if !self.evaluate_geometry(PROBE_PLUS, context, bounds) {
                continue;
            }
            let divisor = high_q - low_q;
            let (minus, plus) = (&self.states[PROBE_MINUS], &self.states[PROBE_PLUS]);
            for landmark in 0..landmark_count {
                for axis in 0..DIRECTION_COMPONENTS {
                    let minus_value = self.landmark_component(&minus.forward, landmark, axis);
                    let plus_value = self.landmark_component(&plus.forward, landmark, axis);
                    let index = (landmark * DIRECTION_COMPONENTS + axis) * DOFS + dof;
                    self.jacobian[index] = (plus_value - minus_value) / (divisor * self.span);
                }
            }
            let elbow_offset = dof;
            self.elbow_jacobian[elbow_offset] =
                (plus.forward.elbow.x - minus.forward.elbow.x) / (divisor * self.span);
            self.elbow_jacobian[DOFS + elbow_offset] =
                (plus.forward.elbow.y - minus.forward.elbow.y) / (divisor * self.span);
            self.elbow_jacobian[2 * DOFS + elbow_offset] =
                (plus.forward.elbow.z - minus.forward.elbow.z) / (divisor * self.span);
            for point_index in 0..self.states[state].points.len() {
                let minus = &self.states[PROBE_MINUS].points[point_index].position;
                let plus = &self.states[PROBE_PLUS].points[point_index].position;
                let offset = point_index * DIRECTION_COMPONENTS * DOFS + dof;
                self.point_jacobian[offset] = (plus.x - minus.x) / divisor;
                self.point_jacobian[offset + DOFS] = (plus.y - minus.y) / divisor;
                self.point_jacobian[offset + 2 * DOFS] = (plus.z - minus.z) / divisor;
            }
        }
        self.normal_matrix.fill(0.0);
        self.right_hand.fill(0.0);
        for row in 0..landmark_count * DIRECTION_COMPONENTS {
            let offset = row * DOFS;
            for i in 0..DOFS {
                let ji = self.jacobian[offset + i];
                self.right_hand[i] += ji * self.residual[row];
                for j in 0..DOFS {
                    self.normal_matrix[i * DOFS + j] += ji * self.jacobian[offset + j];
                }
            }
        }
        self.normal_matrix.iter().all(|v| v.is_finite())
            && self.right_hand.iter().all(|v| v.is_finite())
    }

    // arm-path.ts ArmStepSolver.linearizePenetration
    fn linearize_penetration(
        &mut self,
        state: usize,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
        reach: f64,
    ) -> bool {
        self.point_jacobian.fill(0.0);
        let q = self.states[state].q;
        for dof in 0..DOFS {
            let h = DIFFERENCE_SCALE * js_max(1.0, q[dof].abs());
            let can_minus = q[dof] - h >= bounds.lower[dof];
            let can_plus = q[dof] + h <= bounds.upper[dof];
            if !(can_minus || can_plus) {
                continue;
            }
            let low_q = if can_minus { q[dof] - h } else { q[dof] };
            let high_q = if can_plus { q[dof] + h } else { q[dof] };
            if high_q == low_q {
                continue;
            }
            self.states[PROBE_MINUS].q = q;
            self.states[PROBE_PLUS].q = q;
            self.states[PROBE_MINUS].q[dof] = low_q;
            self.states[PROBE_PLUS].q[dof] = high_q;
            if !self.evaluate_geometry(PROBE_MINUS, context, bounds) {
                return false;
            }
            if !self.evaluate_geometry(PROBE_PLUS, context, bounds) {
                return false;
            }
            let divisor = high_q - low_q;
            for point_index in 0..self.states[state].points.len() {
                let minus = &self.states[PROBE_MINUS].points[point_index].position;
                let plus = &self.states[PROBE_PLUS].points[point_index].position;
                let offset = point_index * DIRECTION_COMPONENTS * DOFS + dof;
                self.point_jacobian[offset] = (plus.x - minus.x) / divisor;
                self.point_jacobian[offset + DOFS] = (plus.y - minus.y) / divisor;
                self.point_jacobian[offset + 2 * DOFS] = (plus.z - minus.z) / divisor;
            }
        }

        self.normal_matrix.fill(0.0);
        self.right_hand.fill(0.0);
        let s = &self.states[state];
        for clearance in &s.clearances {
            if !clearance.valid || clearance.distance >= 0.0 {
                continue;
            }
            let Some(point_index) = clearance.point_index.filter(|&p| p < s.points.len()) else {
                return false;
            };
            let row_offset = point_index * DIRECTION_COMPONENTS * DOFS;
            let margin = js_max(RESTORE_MARGIN, -clearance.distance * reach);
            let residual = (clearance.distance - margin) / self.span;
            let n = &clearance.normal;
            let pj = &self.point_jacobian;
            for i in 0..DOFS {
                let ji = (n.x * pj[row_offset + i]
                    + n.y * pj[row_offset + DOFS + i]
                    + n.z * pj[row_offset + 2 * DOFS + i])
                    / self.span;
                self.right_hand[i] -= ji * residual;
                for j in 0..DOFS {
                    let jj = (n.x * pj[row_offset + j]
                        + n.y * pj[row_offset + DOFS + j]
                        + n.z * pj[row_offset + 2 * DOFS + j])
                        / self.span;
                    self.normal_matrix[i * DOFS + j] += ji * jj;
                }
            }
        }
        self.normal_matrix.iter().all(|v| v.is_finite())
            && self.right_hand.iter().all(|v| v.is_finite())
    }

    // arm-path.ts ArmStepSolver.landmarkComponent
    fn landmark_component(&self, result: &ArmForwardResult, landmark: usize, axis: usize) -> f64 {
        let mut value = component(&result.wrist, axis);
        if landmark == 1 {
            value += self.hand_length * component(&result.h, axis);
        } else if landmark != 0 {
            value += self.hand_length * component(&result.palm, axis);
        }
        value
    }

    // arm-path.ts ArmStepSolver.initialDamping
    fn initial_damping(&self) -> f64 {
        let mut trace = 0.0;
        for i in 0..DOFS {
            trace += self.normal_matrix[i * DOFS + i];
        }
        js_max(trace / DOFS as f64, 1e-12) * 1e-4
    }

    // arm-path.ts ArmStepSolver.buildHessian
    fn build_hessian(&mut self, damping: f64) {
        self.hessian = self.normal_matrix;
        for i in 0..DOFS {
            self.hessian[i * DOFS + i] += damping;
        }
    }

    // arm-path.ts ArmStepSolver.makeConstrainedStep
    //
    // `unconstrained` is the TS argument of that name; the clearances are always the stepped
    // state's own, which the TS passes beside it.
    fn make_constrained_step(
        &mut self,
        state: usize,
        bounds: &ResolvedBounds,
        unconstrained: &[f64; DOFS],
        include_clearance_constraints: bool,
        nullspace: bool,
    ) -> bool {
        #[cfg(test)]
        {
            self.trace.qp_calls[self.trace.iteration] += 1;
        }
        self.last_qp_result = None;
        let q = self.states[state].q;
        let mut constraint_count = 0;
        for dof in 0..DOFS {
            let lower_offset = constraint_count * DOFS;
            constraint_count += 1;
            self.qp_a[lower_offset..lower_offset + DOFS].fill(0.0);
            self.qp_a[lower_offset + dof] = 1.0;
            self.qp_b[constraint_count - 1] = bounds.lower[dof] - q[dof];
            let upper_offset = constraint_count * DOFS;
            constraint_count += 1;
            self.qp_a[upper_offset..upper_offset + DOFS].fill(0.0);
            self.qp_a[upper_offset + dof] = -1.0;
            self.qp_b[constraint_count - 1] = q[dof] - bounds.upper[dof];
        }
        if include_clearance_constraints {
            let s = &self.states[state];
            for row in 0..s.clearances.len() {
                let clearance = &s.clearances[row];
                let forced = self.forced_rows[row];
                if !(clearance.valid || forced) {
                    continue;
                }
                let point_index = if forced {
                    self.forced_point_index[row]
                } else {
                    clearance.point_index
                };
                let Some(point_index) = point_index.filter(|&p| p < s.points.len()) else {
                    continue;
                };
                let displacement =
                    predicted_point_displacement(&self.point_jacobian, point_index, unconstrained);
                if !(nullspace || forced)
                    && clearance.distance
                        > clearance.normal.length() * displacement + self.roundoff_tolerance
                {
                    continue;
                }
                if constraint_count >= self.qp_capacity {
                    return false;
                }
                let offset = constraint_count * DOFS;
                let normal = if forced {
                    &self.forced_normals[row]
                } else {
                    &clearance.normal
                };
                for dof in 0..DOFS {
                    let jx = self.point_jacobian[point_index * 3 * DOFS + dof];
                    let jy = self.point_jacobian[(point_index * 3 + 1) * DOFS + dof];
                    let jz = self.point_jacobian[(point_index * 3 + 2) * DOFS + dof];
                    self.qp_a[offset + dof] =
                        (normal.x * jx + normal.y * jy + normal.z * jz) / self.span;
                }
                let distance = if forced {
                    let mut scratch = Vec3::default();
                    scratch.sub_vectors(&s.points[point_index].position, &self.forced_points[row]);
                    self.forced_distance[row] + normal.dot(&scratch)
                } else {
                    clearance.distance
                };
                self.qp_b[constraint_count] = -distance / self.span;
                constraint_count += 1;
            }
        }
        for constraint in 0..constraint_count {
            let a_offset = constraint * DOFS;
            if nullspace {
                self.qp_b[constraint] -= dot_row(&self.qp_a, constraint, &self.primary_delta, 0);
                self.secondary_vector
                    .copy_from_slice(&self.qp_a[a_offset..a_offset + DOFS]);
                project_to_primary_nullspace(
                    &self.row_basis,
                    self.primary_basis_count,
                    &mut self.secondary_vector,
                    0,
                );
                if !solve_linear(
                    &mut self.cholesky,
                    &mut self.solve_scratch,
                    &self.hessian,
                    &self.secondary_vector,
                    &mut self.qp_z,
                    0,
                    a_offset,
                ) {
                    return false;
                }
                project_to_primary_nullspace(
                    &self.row_basis,
                    self.primary_basis_count,
                    &mut self.qp_z,
                    a_offset,
                );
            } else if !solve_linear(
                &mut self.cholesky,
                &mut self.solve_scratch,
                &self.hessian,
                &self.qp_a,
                &mut self.qp_z,
                a_offset,
                a_offset,
            ) {
                return false;
            }
            let denominator = dot_row(&self.qp_a, constraint, &self.qp_z, a_offset);
            if !(denominator > 1e-16) && self.qp_b[constraint] > CONSTRAINT_EPSILON {
                return false;
            }
        }
        let result = solve_dual_active_set(
            &self.qp_a,
            &self.qp_b,
            &self.qp_z,
            constraint_count,
            unconstrained,
            &mut self.qp_delta,
            &mut self.qp_lambda,
            &mut self.qp_scratch,
        );
        #[cfg(test)]
        {
            self.trace.qp_results[result as usize] += 1;
        }
        if result != QpResult::Optimal {
            self.last_qp_result = Some(result);
            return false;
        }
        if nullspace {
            project_to_primary_nullspace(
                &self.row_basis,
                self.primary_basis_count,
                &mut self.qp_delta,
                0,
            );
        }
        for constraint in 0..constraint_count {
            if dot_row(&self.qp_a, constraint, &self.qp_delta, 0)
                < self.qp_b[constraint] - CONSTRAINT_EPSILON
            {
                return false;
            }
        }
        for dof in 0..DOFS {
            let endpoint = q[dof]
                + self.qp_delta[dof]
                + if nullspace {
                    self.primary_delta[dof]
                } else {
                    0.0
                };
            if !endpoint.is_finite() {
                return false;
            }
            let bounded = js_max(bounds.lower[dof], js_min(bounds.upper[dof], endpoint));
            if (bounded - endpoint).abs() > CONSTRAINT_EPSILON {
                return false;
            }
            // Clamping individual coordinates would leave the primary nullspace.
            if !nullspace {
                self.qp_delta[dof] = bounded - q[dof];
            }
        }
        for constraint in 0..constraint_count {
            if dot_row(&self.qp_a, constraint, &self.qp_delta, 0)
                < self.qp_b[constraint] - CONSTRAINT_EPSILON
            {
                return false;
            }
        }
        if !self.qp_delta.iter().all(|v| v.is_finite()) {
            return false;
        }
        self.last_step_temporal = false;
        for dof in 0..DOFS {
            if self.last_step_temporal {
                break;
            }
            self.last_step_temporal = (bounds.lower_temporal[dof] && self.qp_lambda[2 * dof] > 0.0)
                || (bounds.upper_temporal[dof] && self.qp_lambda[2 * dof + 1] > 0.0);
        }
        #[cfg(test)]
        {
            self.trace.temporal_steps += usize::from(self.last_step_temporal);
        }
        self.last_qp_result = Some(QpResult::Optimal);
        true
    }

    // arm-path.ts ArmStepSolver.rememberFailedRows
    fn remember_failed_rows(&mut self, state: usize) {
        let s = &self.states[state];
        for i in 0..s.clearances.len() {
            let row = &s.clearances[i];
            if !row.valid || row.distance >= -self.roundoff_tolerance {
                continue;
            }
            self.forced_rows[i] = true;
            self.forced_distance[i] = row.distance;
            self.forced_normals[i].copy(&row.normal);
            self.forced_point_index[i] = row.point_index;
            let point = row.point_index.expect("a sampled row names its point");
            self.forced_points[i].copy(&s.points[point].position);
            self.new_forced_rows = true;
        }
    }

    // arm-path.ts ArmStepSolver.prepareSweep
    fn prepare_sweep(
        &mut self,
        start: usize,
        end: usize,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
        query_budget: isize,
    ) -> bool {
        self.prepared_sweep_count = 0;
        if query_budget < 1 {
            return false;
        }
        let (start_q, end_q) = (self.states[start].q, self.states[end].q);
        for quarter in 0..3 {
            let fraction = (quarter + 1) as f64 / 4.0;
            let state = QUARTER + quarter;
            if !Self::interpolate_sweep_q(
                &mut self.states[state].q,
                &start_q,
                &end_q,
                fraction,
                bounds,
            ) {
                return false;
            }
            if !self.evaluate_geometry(state, context, bounds) {
                return false;
            }
            if !self.remember_sweep_fraction(fraction, query_budget) {
                return false;
            }
        }
        for interval in 0..4 {
            let a = if interval == 0 {
                start
            } else {
                QUARTER + interval - 1
            };
            let b = if interval == 3 {
                end
            } else {
                QUARTER + interval
            };
            if !self.prepare_sweep_interval(
                start,
                end,
                a,
                b,
                interval as f64 / 4.0,
                (interval + 1) as f64 / 4.0,
                0,
                context,
                bounds,
                query_budget,
            ) {
                return false;
            }
        }
        true
    }

    // arm-path.ts ArmStepSolver.prepareSweepInterval
    //
    // Adaptive FK sampling at a fixed proxy resolution; this is not exact mesh CCD.
    #[allow(clippy::too_many_arguments)]
    fn prepare_sweep_interval(
        &mut self,
        full_start: usize,
        full_end: usize,
        a: usize,
        b: usize,
        a_fraction: f64,
        b_fraction: f64,
        depth: usize,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
        query_budget: isize,
    ) -> bool {
        if self.max_point_travel(a, b) <= self.resolution {
            return true;
        }
        if depth >= MAX_SWEEP_DEPTH {
            return false;
        }
        let middle = RECURSIVE + depth;
        let middle_fraction = (a_fraction + b_fraction) / 2.0;
        let (start_q, end_q) = (self.states[full_start].q, self.states[full_end].q);
        if !Self::interpolate_sweep_q(
            &mut self.states[middle].q,
            &start_q,
            &end_q,
            middle_fraction,
            bounds,
        ) {
            return false;
        }
        if !self.evaluate_geometry(middle, context, bounds) {
            return false;
        }
        if !self.remember_sweep_fraction(middle_fraction, query_budget) {
            return false;
        }
        self.prepare_sweep_interval(
            full_start,
            full_end,
            a,
            middle,
            a_fraction,
            middle_fraction,
            depth + 1,
            context,
            bounds,
            query_budget,
        ) && self.prepare_sweep_interval(
            full_start,
            full_end,
            middle,
            b,
            middle_fraction,
            b_fraction,
            depth + 1,
            context,
            bounds,
            query_budget,
        )
    }

    // arm-path.ts ArmStepSolver.rememberSweepFraction
    fn remember_sweep_fraction(&mut self, fraction: f64, query_budget: isize) -> bool {
        if self.prepared_sweep_count >= self.prepared_sweep_fractions.len() {
            return false;
        }
        self.prepared_sweep_fractions[self.prepared_sweep_count] = fraction;
        self.prepared_sweep_count += 1;
        // One additional query is reserved for the candidate endpoint itself.
        (self.prepared_sweep_count + 1) as isize <= query_budget
    }

    // arm-path.ts ArmStepSolver.interpolateSweepQ
    fn interpolate_sweep_q(
        out: &mut [f64; DOFS],
        start: &[f64; DOFS],
        end: &[f64; DOFS],
        fraction: f64,
        bounds: &ResolvedBounds,
    ) -> bool {
        for dof in 0..DOFS {
            let raw = start[dof] + (end[dof] - start[dof]) * fraction;
            if !raw.is_finite() {
                return false;
            }
            let bounded = js_max(bounds.lower[dof], js_min(bounds.upper[dof], raw));
            if (bounded - raw).abs() > CONSTRAINT_EPSILON {
                return false;
            }
            out[dof] = bounded;
        }
        true
    }

    // arm-path.ts ArmStepSolver.validatePreparedSweep
    //
    // Replay the exact geometry-only fraction list with actual environment queries.
    fn validate_prepared_sweep(
        &mut self,
        end: usize,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
        environment: &mut dyn ArmPathEnvironment,
        query_ceiling: usize,
    ) -> bool {
        if environment.row_count() == 0 {
            return true;
        }
        let sample = QUARTER;
        for i in 0..self.prepared_sweep_count {
            let (start_q, end_q) = (self.states[ORIGINAL_START].q, self.states[end].q);
            if !Self::interpolate_sweep_q(
                &mut self.states[sample].q,
                &start_q,
                &end_q,
                self.prepared_sweep_fractions[i],
                bounds,
            ) {
                return false;
            }
            if !self.evaluate_geometry(sample, context, bounds) {
                return false;
            }
            if !self.sample_clearances(sample, environment, query_ceiling) {
                return false;
            }
            self.measure_state(sample);
            if self.states[sample].max_violation > self.roundoff_tolerance {
                self.remember_failed_rows(sample);
                return false;
            }
        }
        true
    }

    // arm-path.ts ArmStepSolver.lineTrialQueryCeiling
    fn line_trial_query_ceiling(&self, line_candidates_used: usize) -> usize {
        if line_candidates_used >= MAX_LINE_SEARCHES {
            return self.environment_batches;
        }
        let remaining_trials = MAX_LINE_SEARCHES - line_candidates_used;
        self.environment_batches
            + (MAX_ENVIRONMENT_BATCHES - self.environment_batches) / remaining_trials
    }

    // arm-path.ts ArmStepSolver.minimumSweepBatches
    fn minimum_sweep_batches(&self, start: usize, end: usize) -> f64 {
        let travel = self.max_point_travel(start, end);
        if !travel.is_finite() {
            return f64::INFINITY;
        }
        js_max(4.0, (travel / self.resolution).ceil())
    }

    // arm-path.ts ArmStepSolver.maxPointTravel
    fn max_point_travel(&self, a: usize, b: usize) -> f64 {
        let (a, b) = (&self.states[a], &self.states[b]);
        let mut max = 0.0;
        for i in 0..a.points.len() {
            max = js_max(max, a.points[i].position.distance_to(&b.points[i].position));
        }
        max
    }

    // arm-path.ts ArmStepSolver.makeSecondaryStep
    fn make_secondary_step(&mut self, state: usize, bounds: &ResolvedBounds) -> bool {
        if !self.request_has_elbow {
            return false;
        }
        let row_count = if self.request_has_palm { 9 } else { 6 };
        let mut basis_count = 0;
        self.row_basis.fill(0.0);
        let mut largest: f64 = 0.0;
        for row in 0..row_count {
            let mut norm = 0.0;
            for dof in 0..DOFS {
                let entry = self.jacobian[row * DOFS + dof];
                norm += entry * entry;
            }
            largest = js_max(largest, sqrt(norm));
        }
        let threshold = DIFFERENCE_SCALE * largest;
        self.primary_rank_threshold = threshold;
        for row in 0..row_count {
            for dof in 0..DOFS {
                self.secondary_vector[dof] = self.jacobian[row * DOFS + dof];
            }
            for _pass in 0..2 {
                for basis_index in 0..basis_count {
                    let offset = basis_index * DOFS;
                    let mut projection = 0.0;
                    for dof in 0..DOFS {
                        projection += self.secondary_vector[dof] * self.row_basis[offset + dof];
                    }
                    for dof in 0..DOFS {
                        self.secondary_vector[dof] -= projection * self.row_basis[offset + dof];
                    }
                }
            }
            let mut norm = 0.0;
            for dof in 0..DOFS {
                let entry = self.secondary_vector[dof];
                norm += entry * entry;
            }
            norm = sqrt(norm);
            if norm <= threshold {
                continue;
            }
            let offset = basis_count * DOFS;
            basis_count += 1;
            for dof in 0..DOFS {
                self.row_basis[offset + dof] = self.secondary_vector[dof] / norm;
            }
        }
        self.primary_basis_count = basis_count;
        if basis_count >= DOFS {
            return false;
        }

        self.projected_elbow_jacobian.fill(0.0);
        for axis in 0..DIRECTION_COMPONENTS {
            for dof in 0..DOFS {
                self.secondary_vector[dof] = self.elbow_jacobian[axis * DOFS + dof];
            }
            for basis_index in 0..basis_count {
                let offset = basis_index * DOFS;
                let mut projection = 0.0;
                for dof in 0..DOFS {
                    projection += self.secondary_vector[dof] * self.row_basis[offset + dof];
                }
                for dof in 0..DOFS {
                    self.secondary_vector[dof] -= projection * self.row_basis[offset + dof];
                }
            }
            self.projected_elbow_jacobian[axis * DOFS..axis * DOFS + DOFS]
                .copy_from_slice(&self.secondary_vector);
        }
        self.normal_matrix.fill(0.0);
        self.right_hand.fill(0.0);
        let elbow = self.states[state].forward.elbow;
        let elbow_error_x = (self.target_elbow.x - elbow.x) / self.span
            - dot_row(&self.elbow_jacobian, 0, &self.primary_delta, 0);
        let elbow_error_y = (self.target_elbow.y - elbow.y) / self.span
            - dot_row(&self.elbow_jacobian, 1, &self.primary_delta, 0);
        let elbow_error_z = (self.target_elbow.z - elbow.z) / self.span
            - dot_row(&self.elbow_jacobian, 2, &self.primary_delta, 0);
        let pj = &self.projected_elbow_jacobian;
        for i in 0..DOFS {
            for j in 0..DOFS {
                for axis in 0..DIRECTION_COMPONENTS {
                    self.normal_matrix[i * DOFS + j] += pj[axis * DOFS + i] * pj[axis * DOFS + j];
                }
            }
            self.right_hand[i] = pj[i] * elbow_error_x
                + pj[DOFS + i] * elbow_error_y
                + pj[2 * DOFS + i] * elbow_error_z;
        }
        // The pole may not spend wrist deviation past the comfortable band the hand does not need.
        let excess = self.deviation_excess(self.states[state].q[6] + self.primary_delta[6]);
        if excess != 0.0 {
            let row = &mut self.comfort_row;
            row.fill(0.0);
            row[6] = 1.0;
            project_to_primary_nullspace(&self.row_basis, self.primary_basis_count, row, 0);
            for i in 0..DOFS {
                for j in 0..DOFS {
                    self.normal_matrix[i * DOFS + j] += DEVIATION_COMFORT_WEIGHT * row[i] * row[j];
                }
                self.right_hand[i] -= DEVIATION_COMFORT_WEIGHT * row[i] * excess;
            }
        }
        let mut trace = 0.0;
        for i in 0..DOFS {
            trace += self.normal_matrix[i * DOFS + i];
        }
        let damping = js_max(trace / DOFS as f64, 1e-12) * 1e-4;
        self.build_hessian(damping);
        project_to_primary_nullspace(
            &self.row_basis,
            self.primary_basis_count,
            &mut self.right_hand,
            0,
        );
        if !solve_linear(
            &mut self.cholesky,
            &mut self.solve_scratch,
            &self.hessian,
            &self.right_hand,
            &mut self.solved,
            0,
            0,
        ) {
            return false;
        }
        // A second projection removes small numerical leakage from the damped solve.
        project_to_primary_nullspace(
            &self.row_basis,
            self.primary_basis_count,
            &mut self.solved,
            0,
        );
        if self.solved.iter().all(|value| value.abs() < 1e-10) {
            return false;
        }
        let unconstrained = self.solved;
        if !self.make_constrained_step(state, bounds, &unconstrained, true, true) {
            return false;
        }
        let leakage = self.primary_rank_threshold * Self::step_norm(&self.qp_delta)
            + Self::lexical_tolerance(0.0);
        for row in 0..row_count {
            if dot_row(&self.jacobian, row, &self.qp_delta, 0).abs() > leakage {
                return false;
            }
        }
        for dof in 0..DOFS {
            self.qp_delta[dof] += self.primary_delta[dof];
        }
        self.qp_delta.iter().all(|v| v.is_finite())
    }

    // arm-path.ts ArmStepSolver.deviationExcess
    //
    // Signed radians `deviation` lies past its comfort aim, zero inside it.
    fn deviation_excess(&self, deviation: f64) -> f64 {
        let [free0, free1] = self.calibration.joints.wrist.deviation.free;
        let lower = free0 + DEVIATION_COMFORT_MARGIN;
        let upper = free1 - DEVIATION_COMFORT_MARGIN;
        if deviation < lower {
            return deviation - lower;
        }
        if deviation > upper {
            return deviation - upper;
        }
        0.0
    }

    // arm-path.ts ArmStepSolver.writeHierarchyCandidate
    fn write_hierarchy_candidate(
        &mut self,
        state: usize,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
        alpha: f64,
        secondary: bool,
    ) -> bool {
        let (q, primary_delta) = (self.states[state].q, self.primary_delta);
        if !self.write_bounded_trial(&q, &primary_delta, alpha, bounds) {
            return false;
        }
        self.states[CANDIDATE].q = self.trial_q;
        if !secondary {
            return true;
        }
        let primary = PROBE_MINUS;
        let hierarchical = PROBE_PLUS;
        self.states[primary].q = self.trial_q;
        if !self.evaluate_geometry(primary, context, bounds) {
            return false;
        }
        let qp_delta = self.qp_delta;
        if self.write_bounded_trial(&q, &qp_delta, alpha, bounds) {
            self.states[hierarchical].q = self.trial_q;
            if self.evaluate_geometry(hierarchical, context, bounds) {
                let retracted = self.retract_elbow(primary, hierarchical, context, bounds);
                #[cfg(test)]
                {
                    self.trace
                        .note_retraction(&self.states, primary, CANDIDATE, retracted);
                }
                if retracted {
                    return true;
                }
            }
        }
        self.states[CANDIDATE].q = self.states[primary].q;
        true
    }

    // arm-path.ts ArmStepSolver.retractElbow
    //
    // A differential nullspace step has second-order hand error. Retract its elbow
    // onto the two-link circle of the primary step's achieved wrist, then preserve
    // that step's achieved hand frame. The linear clearance rows guide the proposal;
    // actual endpoint and original-start sweep queries still decide acceptance.
    fn retract_elbow(
        &mut self,
        primary: usize,
        hierarchical: usize,
        context: &ArmForwardContext,
        bounds: &ResolvedBounds,
    ) -> bool {
        let primary_forward = self.states[primary].forward;
        let mut n = Vec3::default();
        n.sub_vectors(&primary_forward.wrist, &context.shoulder);
        let d = n.length();
        if !(d > self.roundoff_tolerance) {
            return false;
        }
        n.multiply_scalar(1.0 / d);
        let mut center = Vec3::default();
        center.copy(&context.shoulder).add_scaled_vector(
            &n,
            (context.upper_length * context.upper_length
                - context.lower_length * context.lower_length
                + d * d)
                / (2.0 * d),
        );
        let radius = primary_forward.elbow.distance_to(&center);
        if !(radius > self.roundoff_tolerance) {
            return false;
        }
        let mut elbow = Vec3::default();
        elbow.sub_vectors(&self.states[hierarchical].forward.elbow, &center);
        let along = -elbow.dot(&n);
        elbow.add_scaled_vector(&n, along);
        let projected_radius = elbow.length();
        if !(projected_radius > self.roundoff_tolerance) {
            return false;
        }
        elbow
            .multiply_scalar(radius / projected_radius)
            .add(&center);
        let mut directions = ArmDirections::default();
        directions.upper_arm.sub_vectors(&elbow, &context.shoulder);
        directions
            .lower_arm
            .sub_vectors(&primary_forward.wrist, &elbow);
        directions.hand.copy(&primary_forward.h);
        let primary_elbow_flex = self.states[primary].q[3];
        let (previous, candidate) = pair(&mut self.states, hierarchical, CANDIDATE);
        if !configuration_of_directions(
            &directions,
            if self.request_has_palm {
                Some(&primary_forward.palm)
            } else {
                None
            },
            &self.calibration,
            context,
            Some(&previous.configuration),
            &mut candidate.configuration,
        ) {
            return false;
        }
        let configuration = candidate.configuration;
        let q = &mut candidate.q;
        q[0] = configuration.shoulder_plane;
        q[1] = configuration.shoulder_lift * PI;
        q[2] = configuration.humeral_rotation;
        // Fixed wrist distance and link lengths fix unsigned elbow flex exactly.
        // Reusing it avoids an acos round trip crossing an active bound by roundoff.
        q[3] = primary_elbow_flex;
        q[4] = configuration.forearm_roll;
        q[5] = configuration.wrist_flex;
        q[6] = configuration.wrist_dev;
        // Never clamp an inverse result: it would undo the hand-preserving retraction.
        if !self.evaluate_geometry(CANDIDATE, context, bounds) {
            return false;
        }
        let achieved = &self.states[CANDIDATE].forward;
        if achieved.wrist.distance_to(&primary_forward.wrist)
            > SETTLED_POSITION_FRACTION * self.span
            || acos(clamp(achieved.h.dot(&primary_forward.h), -1.0, 1.0)) > SETTLED_ORIENTATION
            || (self.request_has_palm
                && acos(clamp(achieved.palm.dot(&primary_forward.palm), -1.0, 1.0))
                    > SETTLED_ORIENTATION)
        {
            return false;
        }
        self.measure_state(primary);
        self.measure_state(CANDIDATE);
        let (primary, candidate) = (&self.states[primary], &self.states[CANDIDATE]);
        let tolerance = Self::lexical_tolerance(primary.primary_error);
        candidate.primary_error <= primary.primary_error + tolerance
            && candidate.secondary_error < primary.secondary_error - tolerance
    }

    // arm-path.ts ArmStepSolver.better
    fn better(&self, candidate: usize, current: usize) -> bool {
        let (candidate, current) = (&self.states[candidate], &self.states[current]);
        let tolerance = Self::lexical_tolerance(current.primary_error);
        if candidate.max_violation < current.max_violation - self.roundoff_tolerance {
            return true;
        }
        if candidate.max_violation > current.max_violation + self.roundoff_tolerance {
            return false;
        }
        if candidate.primary_error < current.primary_error - tolerance {
            return true;
        }
        if candidate.primary_error > current.primary_error + tolerance {
            return false;
        }
        // Below the tolerance but above settled is a band no step could leave.
        if self.primary_settled(candidate) && !self.primary_settled(current) {
            return true;
        }
        if candidate.secondary_error < current.secondary_error - tolerance {
            return true;
        }
        if candidate.secondary_error > current.secondary_error + tolerance {
            return false;
        }
        Self::configuration_displacement(&candidate.q, &self.start_q)
            < Self::configuration_displacement(&current.q, &self.start_q) - tolerance
    }

    // arm-path.ts ArmStepSolver.improvesPenetration
    fn improves_penetration(&self, candidate: usize, current: usize) -> bool {
        let (candidate, current) = (&self.states[candidate], &self.states[current]);
        if candidate.max_violation < current.max_violation - self.roundoff_tolerance {
            return true;
        }
        if candidate.max_violation > current.max_violation + self.roundoff_tolerance {
            return false;
        }
        let sum_tolerance = 64.0
            * f64::EPSILON
            * js_max(
                js_max(1.0, candidate.penetration_square_sum),
                current.penetration_square_sum,
            );
        candidate.penetration_square_sum < current.penetration_square_sum - sum_tolerance
    }

    // arm-path.ts ArmStepSolver.lexicalTolerance
    fn lexical_tolerance(primary: f64) -> f64 {
        LEXICAL_EPSILON * js_max(1.0, primary)
    }

    // arm-path.ts ArmStepSolver.configurationDisplacement
    fn configuration_displacement(a: &[f64; DOFS], b: &[f64; DOFS]) -> f64 {
        let mut result = 0.0;
        for i in 0..DOFS {
            let delta = a[i] - b[i];
            result += delta * delta;
        }
        result
    }

    // arm-path.ts ArmStepSolver.isSettled
    fn is_settled(&self, state: usize) -> bool {
        let s = &self.states[state];
        self.primary_settled(s)
            && (!self.request_has_elbow
                || s.secondary_error <= SETTLED_POSITION_FRACTION * SETTLED_POSITION_FRACTION)
    }

    // arm-path.ts ArmStepSolver.isPrimarySettled
    fn is_primary_settled(&self, state: usize) -> bool {
        self.primary_settled(&self.states[state])
    }

    /// `isPrimarySettled` on a state already borrowed.
    fn primary_settled(&self, state: &PathState) -> bool {
        state.position_error <= SETTLED_POSITION_FRACTION * self.span
            && state.orientation_error <= SETTLED_ORIENTATION
    }

    // arm-path.ts ArmStepSolver.predictedDescent
    //
    // Descent the damped GN model predicts for `step`: gᵀδ − ½δᵀHδ.
    fn predicted_descent(&self, step: &[f64; DOFS]) -> f64 {
        let mut result = 0.0;
        for i in 0..DOFS {
            let mut curvature = 0.0;
            for j in 0..DOFS {
                curvature += self.hessian[i * DOFS + j] * step[j];
            }
            result += step[i] * (self.right_hand[i] - 0.5 * curvature);
        }
        result
    }

    // arm-path.ts ArmStepSolver.stepNorm
    fn step_norm(step: &[f64; DOFS]) -> f64 {
        let mut sum = 0.0;
        for i in 0..DOFS {
            sum += step[i] * step[i];
        }
        sqrt(sum)
    }

    // arm-path.ts ArmStepSolver.copyState
    fn copy_state(&mut self, source: usize, target: usize) {
        let (source, target) = pair(&mut self.states, source, target);
        target.q = source.q;
        target.configuration = source.configuration;
        copy_forward(&source.forward, &mut target.forward);
        for i in 0..source.points.len() {
            target.points[i].position.copy(&source.points[i].position);
        }
        for i in 0..source.clearances.len() {
            target.clearances[i] = source.clearances[i];
        }
        target.primary_error = source.primary_error;
        target.secondary_error = source.secondary_error;
        target.position_error = source.position_error;
        target.orientation_error = source.orientation_error;
        target.max_violation = source.max_violation;
        target.penetration_square_sum = source.penetration_square_sum;
    }

    // arm-path.ts ArmStepSolver.copyToOutput
    fn copy_to_output(&self, source: usize, out: &mut ArmPathPlanOutput, status: ArmPathStatus) {
        let source = &self.states[source];
        out.q = source.q;
        configuration_from_q(&out.q, &mut out.configuration);
        copy_forward(&source.forward, &mut out.forward);
        for i in 0..source.points.len() {
            out.points[i].position.copy(&source.points[i].position);
        }
        for i in 0..source.clearances.len() {
            out.clearances[i] = source.clearances[i];
        }
        out.status = status;
        out.position_error = source.position_error;
        out.orientation_error = source.orientation_error;
        out.secondary_error = source.secondary_error;
        out.max_violation = source.max_violation;
        out.environment_batches = self.environment_batches;
    }
}

#[cfg(test)]
mod tests;
