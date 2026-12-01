//! `rig/legs.ts`: the grounded lower-body pass.
//!
//! `profile.root` is node 0 of the graph. Bones are graph nodes; a node read as
//! `bone.matrixWorld` in the TS reads the current value here too, without an update.

use super::skeleton::SkeletonRefresh;
use crate::math::f::{expm1, js_max, js_min, sqrt};
use crate::math::{Mat3, Mat4, Quat, Vec3};
use crate::profile::{BoneSlot, Profile, Side};
use crate::scene::graph::Graph;

const ROOT: u32 = 0;

/// The two sides are kept explicit so a one-sided rig can never look grounded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LegState {
    pub(crate) upper: u32,
    pub(crate) lower: u32,
    pub(crate) foot: u32,
    pub(crate) toe: Option<u32>,
    pub(crate) upper_length: f64,
    pub(crate) lower_length: f64,
    pub(crate) soft_zone: f64,
    pub(crate) upper_rest_q: Quat,
    pub(crate) lower_rest_q: Quat,
    /// Full root-relative rest matrix, retaining affine scale/shear context.
    pub(crate) foot_rest_root_matrix: Mat4,
    pub(crate) toe_rest_q: Option<Quat>,
    /// Solved foot rotation in the metric frame, settled before any bone is written.
    pub(crate) foot_target_q: Quat,
    pub(crate) upper_rest_dir: Vec3,
    pub(crate) lower_rest_dir: Vec3,
    /// Foot origin in profile-root coordinates; this is the ground anchor.
    pub(crate) anchor_root: Vec3,
    /// Rest knee direction projected off the hip-to-ankle line.
    pub(crate) knee_pole: Vec3,
    /// `kneePole` carried through this frame's turn.
    pub(crate) knee_pole_now: Vec3,
    /// Scratch for the solved frame.
    pub(crate) target_metric: Vec3,
    pub(crate) hip_metric: Vec3,
    pub(crate) hip_after: Vec3,
    pub(crate) knee_metric: Vec3,
    pub(crate) reach_axis: Vec3,
    pub(crate) upper_target: Vec3,
    pub(crate) lower_target: Vec3,
    pub(crate) pole: Vec3,
    pub(crate) interval: ReachInterval,
    pub(crate) solution: KneeSolution,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ReachInterval {
    pub(crate) lower: f64,
    pub(crate) upper: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct KneeSolution {
    pub(crate) hip: Vec3,
    pub(crate) target: Vec3,
    pub(crate) knee: Vec3,
    pub(crate) upper_dir: Vec3,
    pub(crate) lower_dir: Vec3,
}

/// The upper leg, lower leg, foot and toe slots of one side.
const fn leg_slots(side: Side) -> [BoneSlot; 4] {
    match side {
        Side::L => [
            BoneSlot::UpperLegL,
            BoneSlot::LowerLegL,
            BoneSlot::FootL,
            BoneSlot::ToeL,
        ],
        Side::R => [
            BoneSlot::UpperLegR,
            BoneSlot::LowerLegR,
            BoneSlot::FootR,
            BoneSlot::ToeR,
        ],
    }
}

/// The grounded lower-body pass.
///
/// A leg is optional data. Profiles that do not resolve a complete pair keep
/// their authored lower-body pose, while a complete standing humanoid gets
/// a two-link solve that keeps both ankle anchors on the floor. The solver
/// works in the local frame of `hips.parent`: applying the inverse frame matrix
/// removes the armature's translation, rotation and authored scale before any
/// length or direction is compared.
///
/// The standing classifier is deliberately a geometry policy, not a medical
/// range-of-motion claim. It requires a nearly extended hip-to-ankle span, a
/// mostly vertical descent, and level ankles. A seated, quadruped, or partial
/// profile therefore opts out without changing the pose authored by the caller.
///
/// The TS instance holds the profile; the port borrows it per call.
#[derive(Clone, Debug, PartialEq)]
pub struct GroundedLegs {
    root: u32,
    metric: u32,
    hips: u32,
    pub(crate) legs: [LegState; 2],

    metric_inverse: Mat4,
    metric_inverse_linear: Mat3,
    root_metric_frame: Mat4,
    turn_matrix: Mat4,
    turn_linear: Mat3,
    metric_up: Vec3,
}

impl GroundedLegs {
    /// Geometry-only safeguards. These are not pose tuning values.
    pub const EPS: f64 = 1e-9;
    pub const STANDING_RATIO: f64 = 0.9;
    pub const STANDING_DESCENT: f64 = 0.8;
    pub const ANKLE_LEVEL: f64 = 0.05;
    /// 0.45 m bones: hard lock drops 5° in the first 1 mm; a full 1% zone gives
    /// about 0.9°/mm. Capped at captured rest slack; needs a render check.
    pub const SOFT_REACH: f64 = 0.01;
    /// A few Float32 ULPs from GLB export are still an authored uniform scale.
    pub const SCALE_ISOTROPY_EPS: f64 = 1e-6;

    const WORLD_UP: Vec3 = Vec3::new(0.0, 1.0, 0.0);

    // legs.ts GroundedLegs.create
    //
    // Build a grounded solver when the profile describes a human standing pair.
    //
    // `restOf` is supplied by `Rig`, which owns the complete rest-quaternion
    // table. Keeping that callback at this boundary means the leg pass does not
    // need to know how the rest pose was captured.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    pub fn create(
        profile: &Profile,
        graph: &mut Graph,
        rest_of: &dyn Fn(u32) -> Quat,
    ) -> Option<GroundedLegs> {
        // A stated anatomy table means the avatar is deliberately outside the
        // engine's human assumptions. `profile.anatomy` is also checked because a
        // caller may attach the override after profile construction in a test or
        // in a custom loader.
        //
        // The numeric profile carries the avatar's override and a later one in the same field.
        if profile.anatomy.is_some() {
            return None;
        }

        let hips = profile.bone(BoneSlot::Hips)?;
        let metric = graph.parent_of(hips)?;

        graph.update_matrix_world(ROOT, true);
        graph.update_world_matrix(metric, true, false, false);

        let root = ROOT;
        let mut metric_inverse = graph.current_matrix_world(metric);
        metric_inverse.invert();
        let mut root_inverse = graph.current_matrix_world(root);
        root_inverse.invert();

        let mut built: [Option<LegState>; 2] = [None, None];
        let mut world_foot_l = Vec3::default();
        let mut world_foot_r = Vec3::default();

        for side in Side::BOTH {
            let [upper, lower, foot, toe] = leg_slots(side).map(|slot| profile.bone(slot));
            // The toe is an orientation follower only. A missing toe is valid; any
            // missing core link disables the whole pair rather than grounding one
            // side and leaving the other to drift.
            let (Some(upper), Some(lower), Some(foot)) = (upper, lower, foot) else {
                return None;
            };
            // The metric direction is the translation to the direct child. A name
            // match through a twist/helper branch is not enough to aim safely, so a
            // core chain with an interposed or disjoint bone opts out.
            if graph.parent_of(upper) != Some(hips)
                || graph.parent_of(lower) != Some(upper)
                || graph.parent_of(foot) != Some(lower)
            {
                return None;
            }
            // Root scale is removed by the metric frame, but an anisotropic scale on
            // a controlled bone changes a child offset as that bone rotates. The
            // two-link geometry cannot represent that affine segment, so opt out
            // rather than silently slipping the foot.
            if ![hips, upper, lower, foot]
                .iter()
                .all(|&value| uniform_scale(&graph.local_scale(value)))
            {
                return None;
            }
            // A non-direct optional toe is ignored: it cannot be given the promised
            // rest-local orientation without also solving the intervening chain.
            let supported_toe = toe.filter(|&t| graph.parent_of(t) == Some(foot));

            graph.update_world_matrix(upper, true, false, false);
            graph.update_world_matrix(lower, true, false, false);
            graph.update_world_matrix(foot, true, false, false);
            if let Some(t) = supported_toe {
                graph.update_world_matrix(t, true, false, false);
            }

            let mut upper_rest_dir = graph.local_position(lower);
            let mut lower_rest_dir = graph.local_position(foot);
            let upper_dir_length = upper_rest_dir.length();
            let lower_dir_length = lower_rest_dir.length();
            if !(upper_dir_length > Self::EPS && lower_dir_length > Self::EPS) {
                return None;
            }
            upper_rest_dir.multiply_scalar(1.0 / upper_dir_length);
            lower_rest_dir.multiply_scalar(1.0 / lower_dir_length);

            let normalized = |b: u32| {
                let mut q = rest_of(b);
                q.normalize();
                q
            };
            let upper_rest_q = normalized(upper);
            let lower_rest_q = normalized(lower);
            let foot_rest_q = normalized(foot);
            let toe_rest_q = supported_toe.map(normalized);
            if !(valid_quaternion(&upper_rest_q)
                && valid_quaternion(&lower_rest_q)
                && valid_quaternion(&foot_rest_q))
                || toe_rest_q.is_some_and(|q| !valid_quaternion(&q))
            {
                return None;
            }

            let mut upper_metric = graph.world_position(upper);
            upper_metric.apply_matrix4(&metric_inverse);
            let mut lower_metric = graph.world_position(lower);
            lower_metric.apply_matrix4(&metric_inverse);
            let mut foot_metric_at_rest = graph.world_position(foot);
            foot_metric_at_rest.apply_matrix4(&metric_inverse);
            let upper_length = upper_metric.distance_to(&lower_metric);
            let lower_length = lower_metric.distance_to(&foot_metric_at_rest);
            if !(upper_length.is_finite()
                && lower_length.is_finite()
                && upper_length > Self::EPS
                && lower_length > Self::EPS)
            {
                return None;
            }

            graph.world_position(hips);
            let world_foot = graph.world_position(foot);
            if side == Side::L {
                world_foot_l = world_foot;
            } else {
                world_foot_r = world_foot;
            }

            let mut hip_metric = graph.world_position(upper);
            hip_metric.apply_matrix4(&metric_inverse);
            let mut knee_metric = graph.world_position(lower);
            knee_metric.apply_matrix4(&metric_inverse);
            let mut foot_metric = graph.world_position(foot);
            foot_metric.apply_matrix4(&metric_inverse);
            let mut rest_reach = foot_metric;
            rest_reach.sub(&hip_metric);
            let rest_reach_sq = rest_reach.length_sq();
            if !(rest_reach_sq > Self::EPS) {
                return None;
            }
            knee_metric.sub(&hip_metric);
            let along = -knee_metric.dot(&rest_reach) / rest_reach_sq;
            knee_metric.add_scaled_vector(&rest_reach, along);
            let rest_pole_scale =
                Self::EPS * js_max(js_max(1.0, rest_reach_sq), knee_metric.length_sq());
            if knee_metric.length_sq() > rest_pole_scale {
                knee_metric.normalize();
            } else {
                knee_metric.set(0.0, 0.0, 0.0);
            }

            // Root-relative orientation is captured through the root inverse. A
            // world quaternion would include an armature scale and can decompose to
            // a different rotation when that scale is non-uniform.
            let mut foot_root_matrix = root_inverse;
            foot_root_matrix.multiply(&graph.current_matrix_world(foot));
            let mut foot_root_q = Quat::default();
            foot_root_matrix.decompose(
                &mut Vec3::default(),
                &mut foot_root_q,
                &mut Vec3::default(),
            );
            foot_root_q.normalize();
            if !valid_quaternion(&foot_root_q) {
                return None;
            }

            let mut anchor_root = graph.world_position(foot);
            anchor_root.apply_matrix4(&root_inverse);
            let mut state = LegState {
                upper,
                lower,
                foot,
                toe: supported_toe,
                upper_length,
                lower_length,
                soft_zone: js_min(
                    Self::SOFT_REACH * (upper_length + lower_length),
                    js_max(0.0, upper_length + lower_length - sqrt(rest_reach_sq)),
                ),
                upper_rest_q,
                lower_rest_q,
                foot_rest_root_matrix: foot_root_matrix,
                toe_rest_q,
                foot_target_q: Quat::default(),
                upper_rest_dir,
                lower_rest_dir,
                anchor_root,
                knee_pole: if knee_metric.length_sq() > Self::EPS {
                    knee_metric
                } else {
                    Vec3::default()
                },
                knee_pole_now: Vec3::default(),
                target_metric: Vec3::default(),
                hip_metric: Vec3::default(),
                hip_after: Vec3::default(),
                knee_metric: Vec3::default(),
                reach_axis: Vec3::default(),
                upper_target: Vec3::default(),
                lower_target: Vec3::default(),
                pole: Vec3::default(),
                interval: ReachInterval::default(),
                solution: KneeSolution::default(),
            };

            // A straight rest leg has no authored bend direction. Capture a stable
            // anatomical-forward fallback once, so the sign cannot alternate as a
            // moving target crosses the forward plane.
            if state.knee_pole.length_sq() <= Self::EPS {
                let mut body_forward = Vec3::default();
                anatomical_forward(profile, graph, &metric_inverse, &mut body_forward);
                project_pole(&body_forward, &rest_reach, &mut state.knee_pole);
                if state.knee_pole.length_sq() <= Self::EPS {
                    return None;
                }
            }

            built[side as usize] = Some(state);
        }

        let (Some(left), Some(right)) = (built[0], built[1]) else {
            return None;
        };

        let world_hip = graph.world_position(hips);
        // Standing classification is intentionally expressed in world geometry.
        // The solver lengths above are metric-frame units (which may be centimetres
        // under a 0.01 armature scale), while this policy compares the visible
        // hip-to-ankle span with the visible thigh and shin spans.
        let world_upper_l = graph.world_position(left.upper);
        let world_knee_l = graph.world_position(left.lower);
        let world_upper_r = graph.world_position(right.upper);
        let world_knee_r = graph.world_position(right.lower);
        let total_l =
            world_upper_l.distance_to(&world_knee_l) + world_knee_l.distance_to(&world_foot_l);
        let total_r =
            world_upper_r.distance_to(&world_knee_r) + world_knee_r.distance_to(&world_foot_r);
        let ratio_l = world_hip.distance_to(&world_foot_l) / total_l;
        let ratio_r = world_hip.distance_to(&world_foot_r) / total_r;
        let descent_l = (world_hip.y - world_foot_l.y) / total_l;
        let descent_r = (world_hip.y - world_foot_r.y) / total_r;
        let standing_l = ratio_l >= Self::STANDING_RATIO && descent_l >= Self::STANDING_DESCENT;
        let standing_r = ratio_r >= Self::STANDING_RATIO && descent_r >= Self::STANDING_DESCENT;
        let mean_length = (total_l + total_r) * 0.5;
        let ankle_height = (world_foot_l.y - world_foot_r.y).abs();
        if !(standing_l && standing_r) || ankle_height > Self::ANKLE_LEVEL * mean_length {
            return None;
        }

        Some(GroundedLegs {
            root,
            metric,
            hips,
            legs: [left, right],
            metric_inverse: Mat4::default(),
            metric_inverse_linear: Mat3::default(),
            root_metric_frame: Mat4::default(),
            turn_matrix: Mat4::default(),
            turn_linear: Mat3::default(),
            metric_up: Vec3::default(),
        })
    }

    // legs.ts GroundedLegs.stancePivot
    //
    // The point on the floor a turning body pivots about: the midpoint of the two
    // rest ankle anchors, in world space.
    pub fn stance_pivot(&self, graph: &mut Graph) -> Vec3 {
        graph.update_world_matrix(self.root, true, false, false);
        let mut out = self.legs[0].anchor_root;
        out.add(&self.legs[1].anchor_root).multiply_scalar(0.5);
        out.apply_matrix4(&graph.current_matrix_world(self.root));
        out
    }

    // legs.ts GroundedLegs.apply
    //
    // Keep the rest ankle anchors fixed on the floor, or lift them by `rise`
    // while a hop is airborne. A failed common reach leaves every bone as the
    // caller posed it for this frame; slipping one foot to make the other reach
    // would be much more visible than retaining the authored pose.
    //
    // A non-zero `turn` (radians about world up) rotates the anchors, the knee
    // poles and the foot orientations about the stance centre first, so the solve
    // that follows is the rest configuration turned and nothing else.
    //
    // A `skeleton` refreshes in place of the whole scene, for a caller that knows
    // nothing but bones has moved since the scene's last full pass.
    pub fn apply(
        &mut self,
        profile: &Profile,
        graph: &mut Graph,
        rise: f64,
        turn: f64,
        skeleton: Option<&SkeletonRefresh>,
    ) -> bool {
        // Unconditional and first: `Rig.applyBodyContext` relies on this pass, plus
        // each write below refreshing its own subtree, to leave the scene fresh.
        match skeleton {
            Some(skeleton) => skeleton.run(graph),
            None => graph.update_matrix_world(self.root, true),
        }
        graph.update_world_matrix(self.metric, true, false, false);
        let metric_world = graph.current_matrix_world(self.metric);
        self.metric_inverse.copy(&metric_world).invert();
        self.metric_inverse_linear
            .set_from_matrix4(&self.metric_inverse);
        self.metric_up
            .copy(&Self::WORLD_UP)
            .apply_matrix3(&self.metric_inverse_linear);
        if self.metric_up.length_sq() <= Self::EPS {
            return false;
        }

        let lift = if rise.is_finite() {
            js_max(0.0, rise)
        } else {
            0.0
        };
        let root_world = graph.current_matrix_world(self.root);
        self.root_metric_frame
            .copy(&self.metric_inverse)
            .multiply(&root_world);
        let mut root_metric_q = Quat::default();
        self.root_metric_frame.decompose(
            &mut Vec3::default(),
            &mut root_metric_q,
            &mut Vec3::default(),
        );
        if !valid_quaternion(&root_metric_q) {
            return false;
        }

        let yaw = if turn.is_finite() { turn } else { 0.0 };
        if yaw != 0.0 {
            let turn_pivot = self.stance_pivot(graph);
            let mut turn_scratch = Mat4::default();
            self.turn_matrix
                .make_translation(turn_pivot.x, turn_pivot.y, turn_pivot.z)
                .multiply(turn_scratch.make_rotation_y(yaw));
            self.turn_matrix.multiply(turn_scratch.make_translation(
                -turn_pivot.x,
                -turn_pivot.y,
                -turn_pivot.z,
            ));
            // Metric -> world -> turned -> metric, for the rest knee directions.
            let mut turn_to_pole = self.metric_inverse;
            turn_to_pole
                .multiply(&self.turn_matrix)
                .multiply(&graph.current_matrix_world(self.metric));
            self.turn_linear.set_from_matrix4(&turn_to_pole);
        }
        for state in &mut self.legs {
            state.knee_pole_now = state.knee_pole;
            if yaw != 0.0 {
                state
                    .knee_pole_now
                    .apply_matrix3(&self.turn_linear)
                    .normalize();
            }
        }

        // Root-relative anchors follow the root's current placement. The lift is
        // stated in world metres, then converted to metric coordinates below.
        for s in 0..2 {
            let root_world = graph.current_matrix_world(self.root);
            let state = &mut self.legs[s];
            let mut root_anchor_world = state.anchor_root;
            root_anchor_world.apply_matrix4(&root_world);
            if yaw != 0.0 {
                root_anchor_world.apply_matrix4(&self.turn_matrix);
            }
            root_anchor_world.y += lift;
            state.target_metric = root_anchor_world;
            state.target_metric.apply_matrix4(&self.metric_inverse);
            let upper = state.upper;
            let mut hip_metric = graph.world_position(upper);
            hip_metric.apply_matrix4(&self.metric_inverse);
            self.legs[s].hip_metric = hip_metric;
        }
        // The same downward pelvis correction has to satisfy both legs. Solve the
        // outer-reach intervals first, intersect them, and only then touch hips.
        if !(self.reach_interval(0) && self.reach_interval(1)) {
            return false;
        }
        let lower = js_max(
            js_max(0.0, self.legs[0].interval.lower),
            self.legs[1].interval.lower,
        );
        let upper = js_min(self.legs[0].interval.upper, self.legs[1].interval.upper);
        if !(lower.is_finite() && upper.is_finite()) || lower > upper + Self::EPS {
            return false;
        }

        let delta = lower;
        if !(self.knee_solution(profile, graph, 0, delta)
            && self.knee_solution(profile, graph, 1, delta))
        {
            return false;
        }

        // Preserve the foot's orientation relative to the profile root. Decompose
        // only after composing the full affine chain: multiplying two separately
        // decomposed quaternions loses the interaction between a nested metric
        // frame's non-uniform scale and a tilted foot.
        for s in 0..2 {
            let mut foot_target_metric;
            if yaw != 0.0 {
                foot_target_metric = self.metric_inverse;
                foot_target_metric
                    .multiply(&self.turn_matrix)
                    .multiply(&graph.current_matrix_world(self.root));
            } else {
                foot_target_metric = self.root_metric_frame;
            }
            let state = &mut self.legs[s];
            foot_target_metric.multiply(&state.foot_rest_root_matrix);
            foot_target_metric.decompose(
                &mut Vec3::default(),
                &mut state.foot_target_q,
                &mut Vec3::default(),
            );
            if !valid_quaternion(&state.foot_target_q) {
                return false;
            }
        }

        // Everything above this point is validation and geometry. Apply the one
        // common translation, then aim parent-first so every child reads the new
        // parent matrix rather than a stale one.
        if delta > Self::EPS {
            let mut hips = graph.local_position(self.hips);
            hips.add_scaled_vector(&self.metric_up, -delta);
            graph.set_local_position(self.hips, &hips);
            graph.update_world_matrix(self.hips, false, true, false);
        }

        for s in 0..2 {
            let state = self.legs[s];
            let solution = state.solution;
            self.aim_bone(
                graph,
                state.upper,
                &state.upper_rest_q,
                &state.upper_rest_dir,
                &solution.upper_dir,
            );
            graph.update_world_matrix(state.upper, false, true, false);

            self.aim_bone(
                graph,
                state.lower,
                &state.lower_rest_q,
                &state.lower_rest_dir,
                &solution.lower_dir,
            );
            graph.update_world_matrix(state.lower, false, true, false);

            // The optional toe retains its local rest rotation and therefore follows
            // the foot without acquiring an extra aim.
            let mut parent_inverse_q = self.parent_metric_quaternion(graph, state.foot);
            parent_inverse_q.invert();
            let mut foot_q = parent_inverse_q;
            foot_q.multiply(&state.foot_target_q).normalize();
            graph.set_local_quaternion(state.foot, &foot_q);
            graph.update_world_matrix(state.foot, false, true, false);
            if let (Some(toe), Some(toe_rest_q)) = (state.toe, state.toe_rest_q) {
                graph.set_local_quaternion(toe, &toe_rest_q);
                graph.update_world_matrix(toe, false, true, false);
            }
        }
        true
    }

    // legs.ts GroundedLegs.reachInterval
    //
    // Solve the outer reach interval for one leg under a downward world shift.
    fn reach_interval(&mut self, s: usize) -> bool {
        let state = &mut self.legs[s];
        let mut interval_v = state.hip_metric;
        interval_v.sub(&state.target_metric);
        let a = self.metric_up.length_sq();
        let b = interval_v.dot(&self.metric_up);
        let reach = state.upper_length + state.lower_length;
        let c = interval_v.length_sq() - reach * reach;
        let discriminant = b * b - a * c;
        let scale = js_max(js_max(1.0, b * b), (a * c).abs());
        if discriminant < -Self::EPS * scale {
            return false;
        }
        let root = sqrt(js_max(0.0, discriminant));
        let one = (b - root) / a;
        let two = (b + root) / a;
        let mut lower = js_max(0.0, js_min(one, two));
        let upper = js_max(one, two);
        // Settle the pelvis onto soft reach without moving either ankle anchor.
        // Captured rest slack caps the zone so the authored pose stays a fixed point.
        let distance = sqrt(interval_v.length_sq());
        let soft = soft_reach(
            distance,
            state.upper_length + state.lower_length,
            state.soft_zone,
        );
        if soft < distance {
            let soft_c = interval_v.length_sq() - soft * soft;
            let soft_root = sqrt(js_max(0.0, b * b - a * soft_c));
            lower = js_max(lower, (b - soft_root) / a);
        }
        if !(lower.is_finite() && upper.is_finite()) || upper < -Self::EPS {
            return false;
        }
        state.interval.lower = lower;
        state.interval.upper = upper;
        true
    }

    // legs.ts GroundedLegs.kneeSolution
    //
    // Solve a knee after the common pelvis correction has been selected.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    fn knee_solution(
        &mut self,
        profile: &Profile,
        graph: &mut Graph,
        s: usize,
        delta: f64,
    ) -> bool {
        let metric_up = self.metric_up;
        let mut state = self.legs[s];
        state.hip_after = state.hip_metric;
        state.hip_after.add_scaled_vector(&metric_up, -delta);
        state.reach_axis = state.target_metric;
        state.reach_axis.sub(&state.hip_after);
        let distance = state.reach_axis.length();
        let minimum = (state.upper_length - state.lower_length).abs();
        let maximum = state.upper_length + state.lower_length;
        let tolerance = Self::EPS * js_max(1.0, maximum);
        let ok = 'solve: {
            if !(distance > Self::EPS)
                || distance < minimum - tolerance
                || distance > maximum + tolerance
            {
                break 'solve false;
            }

            state.reach_axis.multiply_scalar(1.0 / distance);
            let along = (state.upper_length * state.upper_length
                - state.lower_length * state.lower_length
                + distance * distance)
                / (2.0 * distance);
            let height_squared = state.upper_length * state.upper_length - along * along;
            if height_squared < -tolerance {
                break 'solve false;
            }
            let height = sqrt(js_max(0.0, height_squared));

            state.pole = state.knee_pole_now;
            let off = -state.pole.dot(&state.reach_axis);
            state.pole.add_scaled_vector(&state.reach_axis, off);
            let mut fallback_pole = Vec3::default();
            if state.pole.length_sq() <= Self::EPS {
                let forward = self.anatomical_forward_direction(profile, graph);
                project_pole(&forward, &state.reach_axis, &mut fallback_pole);
                state.pole = fallback_pole;
            }
            if state.pole.length_sq() <= Self::EPS {
                project_pole(&metric_up, &state.reach_axis, &mut fallback_pole);
                state.pole = fallback_pole;
            }
            if state.pole.length_sq() <= Self::EPS {
                break 'solve false;
            }
            // Keep the selected branch stable even when the fallback projection moves
            // through a near-parallel configuration.
            if state.pole.dot(&state.knee_pole_now) < 0.0 {
                state.pole.negate();
            }
            state.pole.normalize();

            state.knee_metric = state.hip_after;
            state
                .knee_metric
                .add_scaled_vector(&state.reach_axis, along)
                .add_scaled_vector(&state.pole, height);
            state.upper_target = state.knee_metric;
            state.lower_target = state.target_metric;
            state.upper_target.sub(&state.hip_after);
            state.lower_target.sub(&state.knee_metric);
            if state.upper_target.length_sq() <= Self::EPS
                || state.lower_target.length_sq() <= Self::EPS
            {
                break 'solve false;
            }
            state.upper_target.normalize();
            state.lower_target.normalize();
            state.solution.hip = state.hip_after;
            state.solution.target = state.target_metric;
            state.solution.knee = state.knee_metric;
            state.solution.upper_dir = state.upper_target;
            state.solution.lower_dir = state.lower_target;
            true
        };
        self.legs[s] = state;
        ok
    }

    // legs.ts GroundedLegs.anatomicalForwardDirection
    //
    // Read the current anatomical-forward axis without allocating in apply().
    fn anatomical_forward_direction(&self, profile: &Profile, graph: &mut Graph) -> Vec3 {
        let mut out = Vec3::default();
        if let (Some(chest), Some(frame)) = (profile.chest(), profile.body) {
            let mut forward_metric = self.metric_inverse;
            forward_metric.multiply(&graph.current_matrix_world(chest));
            let mut forward_linear = Mat3::default();
            forward_linear.set_from_matrix4(&forward_metric);
            out.copy(&frame.forward).apply_matrix3(&forward_linear);
            if out.length_sq() > Self::EPS {
                out.normalize();
                return out;
            }
        }
        let mut forward_linear = Mat3::default();
        forward_linear.set_from_matrix4(&self.metric_inverse);
        hip_forward(profile, graph, &forward_linear, &mut out);
        out
    }

    // legs.ts GroundedLegs.aimBone
    //
    // Aim one link while retaining its captured local twist/rest frame.
    fn aim_bone(
        &self,
        graph: &mut Graph,
        bone: u32,
        rest_q: &Quat,
        rest_dir: &Vec3,
        target_metric_dir: &Vec3,
    ) {
        let mut parent_inverse_q = self.parent_metric_quaternion(graph, bone);
        parent_inverse_q.invert();
        let mut rest_parent_dir = *rest_dir;
        rest_parent_dir.apply_quaternion(rest_q);
        let mut target_parent_dir = *target_metric_dir;
        target_parent_dir
            .apply_quaternion(&parent_inverse_q)
            .normalize();
        if rest_parent_dir.length_sq() <= Self::EPS {
            return;
        }
        let mut aim_delta_q = Quat::default();
        aim_delta_q.set_from_unit_vectors(rest_parent_dir.normalize(), &target_parent_dir);
        let mut aim_q = aim_delta_q;
        aim_q.multiply(rest_q).normalize();
        graph.set_local_quaternion(bone, &aim_q);
    }

    // legs.ts GroundedLegs.parentMetricQuaternion
    //
    // Pure parent rotation in the metric frame; ancestor scale is discarded.
    fn parent_metric_quaternion(&self, graph: &Graph, bone: u32) -> Quat {
        let mut out = Quat::default();
        let Some(parent) = graph.parent_of(bone) else {
            out.identity();
            return out;
        };
        let mut root_metric = self.metric_inverse;
        root_metric.multiply(&graph.current_matrix_world(parent));
        root_metric.decompose(&mut Vec3::default(), &mut out, &mut Vec3::default());
        out.normalize();
        out
    }
}

// legs.ts validQuaternion
fn valid_quaternion(q: &Quat) -> bool {
    q.x.is_finite() && q.y.is_finite() && q.z.is_finite() && q.w.is_finite()
}

// legs.ts softReach
//
// Identity below the rest-capped join, C1 above it; straight rest uses hard reach.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn soft_reach(distance: f64, maximum: f64, zone: f64) -> f64 {
    let start = maximum - zone;
    if !(distance > start && zone > GroundedLegs::EPS) {
        return distance;
    }
    start - zone * expm1(-(distance - start) / zone)
}

// legs.ts uniformScale
fn uniform_scale(scale: &Vec3) -> bool {
    let maximum = js_max(js_max(scale.x.abs(), scale.y.abs()), scale.z.abs());
    maximum.is_finite()
        && maximum > GroundedLegs::EPS
        && (scale.x - scale.y).abs() <= GroundedLegs::SCALE_ISOTROPY_EPS * maximum
        && (scale.x - scale.z).abs() <= GroundedLegs::SCALE_ISOTROPY_EPS * maximum
}

// legs.ts anatomicalForward
//
// Direction of the body's anatomical forward axis in metric coordinates.
fn anatomical_forward(profile: &Profile, graph: &mut Graph, metric_inverse: &Mat4, out: &mut Vec3) {
    if let (Some(chest), Some(frame)) = (profile.chest(), profile.body) {
        let mut chest_metric = *metric_inverse;
        chest_metric.multiply(&graph.current_matrix_world(chest));
        let mut linear = Mat3::default();
        linear.set_from_matrix4(&chest_metric);
        out.copy(&frame.forward).apply_matrix3(&linear);
        if out.length_sq() > GroundedLegs::EPS {
            out.normalize();
            return;
        }
    }
    let mut linear = Mat3::default();
    linear.set_from_matrix4(metric_inverse);
    hip_forward(profile, graph, &linear, out);
}

// legs.ts hipForward
//
// Without a body frame, forward by the same handedness — up cross the
// character's right — with the right taken from the hips. Zero if they coincide.
fn hip_forward(profile: &Profile, graph: &mut Graph, metric_inverse_linear: &Mat3, out: &mut Vec3) {
    let (Some(left), Some(right)) = (
        profile.bone(BoneSlot::UpperLegL),
        profile.bone(BoneSlot::UpperLegR),
    ) else {
        out.set(0.0, 0.0, 0.0);
        return;
    };
    let mut scratch = graph.world_position(right);
    *out = graph.world_position(left);
    scratch.sub(out);
    out.set(0.0, 1.0, 0.0)
        .cross(&scratch)
        .apply_matrix3(metric_inverse_linear);
    if out.length_sq() > GroundedLegs::EPS {
        out.normalize();
    }
}

// legs.ts projectPole
//
// Project a direction onto the plane normal to `reach`, if it has one.
fn project_pole(direction: &Vec3, reach: &Vec3, out: &mut Vec3) {
    out.copy(direction);
    if reach.length_sq() <= GroundedLegs::EPS {
        out.set(0.0, 0.0, 0.0);
        return;
    }
    let reach_length = sqrt(reach.length_sq());
    let along = -out.dot(reach) / (reach_length * reach_length);
    out.add_scaled_vector(reach, along);
    if out.length_sq() <= GroundedLegs::EPS {
        out.set(0.0, 0.0, 0.0);
        return;
    }
    out.normalize();
}

#[cfg(test)]
mod tests;
