//! `anatomy/arm.ts`: measurement and limiting for one arm.

use super::arm_frame::{humeral_reference, lateral_reference};
use super::cost::{self, ArmMeasurement, ArmStrain, Reading, Seen};
use super::face::FaceSurface;
use super::joints::JointTable;
use super::palm_frame::rest_palm_normals;
use super::strain::{clamp_dof, elevation_ceiling};
use super::volumes::{BodyClearance, BodyVolumeFrame, BodyVolumes};
use crate::math::f::{acos, atan2, cos, hypot, js_max, js_min, sin};
use crate::math::{Vec3, clamp};
use crate::profile::{ArmSlot, BodyFrame, BoneSlot, Finger, Profile, Side};
use crate::scene::graph::Graph;
use core::f64::consts::PI;

// arm.ts rotationTrust
//
// How far humeral rotation can be read off an elbow bent `flex` radians:
// nothing below fifteen degrees, fully by forty-five.
pub fn rotation_trust(flex: f64) -> f64 {
    clamp((flex - 0.26) / 0.52, 0.0, 1.0)
}

/// Measurement and limiting for one arm.
///
/// Holds its scratch vectors because it runs twice a frame for hours; the
/// measurement is a dozen dot products and allocating for it would be the
/// dominant cost.
///
/// Two halves, and they are kept apart: measuring a pose and bounding one both
/// work on *directions*, which is what makes them portable across rigs, while
/// whether the arm is inside its own chest is a question about positions and
/// lives in `volumes`. What a measured arm costs is `cost`, which needs
/// only the numbers and no geometry at all.
///
/// The world-space frame TS keeps as `up`, `fwd` and `right` is the trunk frame of
/// [`BodyVolumes`], read through [`ArmAnatomy::up`] and its siblings.
#[derive(Clone, Debug)]
pub struct ArmAnatomy {
    /// `profile.body`, chest-local.
    pub frame: Option<BodyFrame>,
    pub limits: JointTable,
    /// `bones.chest ?? bones.spine ?? bones.hips`, read again by every `update` in TS.
    chest: Option<u32>,
    /// Per side: the character's outside.
    pub lateral: Vec3,
    /// Which of ±(palm × forearm) points at the thumb, per [`Side`].
    pub radial_sign: [f64; 2],
    /// The trunk and the head, and everything that asks a question of them.
    body: BodyVolumes,
    /// Filled by `measure`, read by the UI and by the reach cost.
    pub m: ArmMeasurement,
    pub strain: ArmStrain,
}

impl ArmAnatomy {
    // arm.ts ArmAnatomy.constructor
    pub fn new(profile: &Profile, graph: &mut Graph) -> ArmAnatomy {
        let frame = profile.body; // chest-local
        let limits = profile.anatomy.clone().unwrap_or_else(JointTable::human);

        // Which of ±(palm × forearm) points at the thumb. Settled once, from the
        // rest pose, because at solve time the hand is not posed yet and the
        // direction cannot be read off the knuckles.
        let radial_sign = Self::solve_radial(profile, graph);

        let zero = Vec3::default();
        let body = BodyVolumes::new(profile, graph, frame.as_ref(), zero, zero, zero);
        ArmAnatomy {
            frame,
            limits,
            chest: profile.chest(),
            lateral: Vec3::default(),
            radial_sign,
            body,
            m: ArmMeasurement::default(),
            strain: ArmStrain::default(),
        }
    }

    /// World-space up, refreshed once per frame.
    pub fn up(&self) -> &Vec3 {
        &self.body.trunk().up
    }

    /// World-space forward, refreshed once per frame.
    pub fn fwd(&self) -> &Vec3 {
        &self.body.trunk().fwd
    }

    /// World-space right, refreshed once per frame.
    pub fn right(&self) -> &Vec3 {
        &self.body.trunk().right
    }

    // arm.ts ArmAnatomy.axisO
    //
    // Trunk axis origin, world, per frame.
    pub fn axis_o(&self) -> &Vec3 {
        &self.body.trunk().o
    }

    /// The volumes, for the queries `ArmAnatomy` does not forward.
    pub fn body(&self) -> &BodyVolumes {
        &self.body
    }

    // arm.ts ArmAnatomy.solveRadial
    fn solve_radial(p: &Profile, graph: &mut Graph) -> [f64; 2] {
        let mut radial_sign = [1.0, 1.0];
        let palms = rest_palm_normals(p, graph);
        for side in Side::BOTH {
            let hand = p.bone(BoneSlot::arm(ArmSlot::Hand, side));
            let index = p.finger_root(Finger::Index, side);
            let little = p.finger_root(Finger::Little, side);
            let middle = p.finger_root(Finger::Middle, side);
            let palm = palms[side as usize];
            let (Some(hand), Some(index), Some(little), Some(middle), Some(palm)) =
                (hand, index, little, middle, palm)
            else {
                continue;
            };
            graph.update_world_matrix(hand, true, false, false);
            let mut along = graph.world_position(middle);
            along.sub(&graph.world_position(hand)).normalize();
            let mut across = graph.world_position(index);
            across.sub(&graph.world_position(little)).normalize(); // toward the thumb
            let mut n = Vec3::default();
            n.cross_vectors(&palm, &along);
            radial_sign[side as usize] = if n.dot(&across) >= 0.0 { 1.0 } else { -1.0 };
        }
        radial_sign
    }

    // arm.ts ArmAnatomy.update
    //
    // Refresh the world-space body frame. Call once per frame, before measuring.
    pub fn update(&mut self, graph: &mut Graph) -> bool {
        let (Some(frame), Some(chest)) = (self.frame, self.chest) else {
            return false;
        };
        graph.update_world_matrix(chest, true, false, false);
        let q = graph.world_quaternion(chest);
        let mut up = frame.up;
        up.apply_quaternion(&q);
        let mut fwd = frame.forward;
        fwd.apply_quaternion(&q);
        let mut right = frame.right;
        right.apply_quaternion(&q);
        self.body.set_axes(up, right, fwd);
        self.body.update(graph, chest);
        true
    }

    // arm.ts ArmAnatomy.setArm
    //
    // Tell the model where this arm starts and how long its two segments are, so
    // the arm can be *placed* rather than only pointed.
    //
    // Everything else here works on directions, which is what keeps it portable.
    // The torso is the exception: whether the arm is inside the chest is a
    // question about positions, and no amount of angle says it.
    pub fn set_arm(&mut self, s: &Vec3, la: f64, lf: f64, lh: f64) {
        self.body.set_arm(s, la, lf, lh);
    }

    // arm.ts ArmAnatomy.clearArm
    pub fn clear_arm(&mut self) {
        self.body.clear_arm();
    }

    // arm.ts ArmAnatomy.side
    //
    // Point `lateral` at the character's outside for this side.
    fn side(&mut self, side: Side) {
        self.lateral = *self.right();
        if side == Side::L {
            self.lateral.negate();
        }
    }

    // --- measurement --------------------------------------------------------

    // arm.ts ArmAnatomy.shoulder
    //
    // Shoulder position of the upper arm direction, as (elevation, plane).
    //
    // Elevation is measured from the arm hanging straight down, which is where a
    // goniometer measures it from and — usefully — is also a pose no rig can
    // disagree about, unlike a T-pose or an A-pose.
    fn shoulder(&mut self, side: Side, u: &Vec3) -> (f64, f64) {
        self.side(side);
        let up = *self.up();
        let theta = acos(clamp(-u.dot(&up), -1.0, 1.0));
        let mut h = *u;
        h.add_scaled_vector(&up, -h.dot(&up));
        // Straight down: the plane is undefined and so is any limit that uses it.
        let plane = if h.length_sq() < 1e-8 {
            0.0
        } else {
            atan2(h.dot(self.fwd()), h.dot(&self.lateral))
        };
        (theta, plane)
    }

    // arm.ts ArmAnatomy.measure
    //
    // Measure one arm from its three world directions.
    //
    // `palmN` is the palm normal — needed to tell wrist flexion from deviation,
    // since both are a bend of the hand away from the forearm and only the palm
    // says which plane it happened in. Where the caller has a palm *target* it
    // should pass that: it is what the hand is about to be rolled to, and it is
    // known before the aim rather than after it.
    //
    // **Pass null when the palm is genuinely unconstrained**, and the bend is
    // scored as pure flexion — the best orientation available. That is not a
    // shortcut, it is what the arm does: the forearm rolls so the hand bends the
    // way a hand bends. Scoring an unconstrained wrist against an assumed palm
    // charges it for deviation it would never have to make, and a wrist has three
    // times more flexion than deviation, so the difference decides poses.
    //
    // TS defaults `forearmRoll` and `humeralRoll` to 0.
    #[allow(clippy::too_many_arguments)]
    pub fn measure(
        &mut self,
        side: Side,
        u: &Vec3,
        l: &Vec3,
        h: &Vec3,
        palm_n: Option<&Vec3>,
        forearm_roll: f64,
        humeral_roll: f64,
    ) -> &ArmMeasurement {
        self.side(side);

        let (theta, plane) = self.shoulder(side, u);
        self.m.elevation = theta;
        self.m.plane = plane;
        self.m.torso = self.body.torso_depth(u, Some(l), Some(h));

        // Elbow: the angle between the two segments, and nothing else. Straight is
        // zero however the arm is oriented in the world.
        self.m.elbow = acos(clamp(u.dot(l), -1.0, 1.0));

        // Humeral rotation, read off where the elbow points. Meaningless on a
        // straight arm — there is no bend to point anywhere — and reported as
        // neutral there rather than as noise.
        let (up, fwd) = (*self.up(), *self.fwd());
        let mut reference = Vec3::default();
        humeral_reference(u, &up, &fwd, &mut reference);
        let mut perp = Vec3::default();
        lateral_reference(u, &reference, &up, &fwd, &self.lateral, &mut perp);
        // How much the measurement can be trusted: nothing below 15 degrees of
        // elbow bend, fully by 45.
        self.m.rotation_read = rotation_trust(self.m.elbow);
        let mut bend = *l;
        bend.add_scaled_vector(u, -bend.dot(u));
        if self.m.rotation_read > 0.0 && bend.length_sq() > 1e-10 {
            bend.normalize();
            self.m.rotation = atan2(bend.dot(&perp), bend.dot(&reference));
        } else {
            self.m.rotation = 0.0;
        }

        // Twist applied to the humerus about its own axis, which the geometry above
        // cannot see: rolling a bone about the line it points along moves nothing
        // that this model measures. It is the same degree of freedom as the reading
        // from the elbow, so the two add.
        //
        // Applied rotation is known exactly, unlike the inferred kind, so it carries
        // its own confidence: a straight arm whose humerus was deliberately rolled
        // 40 degrees has a rotation worth reporting even though there is no elbow
        // bend to read it from.
        if humeral_roll != 0.0 && !humeral_roll.is_nan() {
            self.m.rotation += humeral_roll;
            self.m.rotation_read =
                js_max(self.m.rotation_read, js_min(1.0, humeral_roll.abs() / 0.09));
        }

        // How far the elbow has come inside the shoulder, 0 when it is directly
        // below or above it and 1 when it points straight across the midline.
        //
        // A direction, not a distance: the elbow sits at S + u * La, so its offset
        // from the shoulder along the body's lateral axis is exactly `u . lateral`
        // times a length that divides straight back out again.
        self.m.inboard = js_max(0.0, -u.dot(&self.lateral));

        self.m.forearm = forearm_roll;

        // Wrist: the swing of the hand away from the forearm, split into the plane
        // the palm faces (flexion) and the plane it lies in (deviation).
        let mut swing = *h;
        swing.add_scaled_vector(l, -swing.dot(l));
        let theta = acos(clamp(l.dot(h), -1.0, 1.0));
        if swing.length_sq() > 1e-10 && theta > 1e-4 {
            swing.normalize();
            match palm_n {
                None => {
                    // Free to roll: the forearm turns until the bend is flexion.
                    self.m.wrist_flex = theta;
                    self.m.wrist_dev = 0.0;
                }
                Some(palm_n) => {
                    let mut n = *palm_n;
                    n.add_scaled_vector(l, -n.dot(l));
                    if n.length_sq() > 1e-10 {
                        n.normalize();
                        let mut rad = Vec3::default();
                        rad.cross_vectors(&n, l)
                            .multiply_scalar(self.radial_sign[side as usize])
                            .normalize();
                        self.m.wrist_flex = theta * swing.dot(&n);
                        self.m.wrist_dev = theta * swing.dot(&rad);
                    } else {
                        self.m.wrist_flex = 0.0;
                        self.m.wrist_dev = theta;
                    }
                }
            }
        } else {
            self.m.wrist_flex = 0.0;
            self.m.wrist_dev = 0.0;
        }

        &self.m
    }

    // arm.ts ArmAnatomy.score
    //
    // Strain per degree of freedom for the last measurement.
    //
    // Returned as a shared object, deliberately: this runs inside a search loop
    // that evaluates a couple of dozen candidates per arm per frame.
    pub fn score(&mut self) -> &ArmStrain {
        cost::score(&self.m, &self.limits, &mut self.strain)
    }

    // arm.ts ArmAnatomy.cost
    //
    // One number for how unlikely a pose is — what the elbow search minimises.
    // See `cost` for what each term is there to prevent.
    pub fn cost(&mut self) -> f64 {
        cost::cost(&self.m, &self.limits, &mut self.strain)
    }

    // arm.ts ArmAnatomy.report
    //
    // A readable snapshot, for the panel. Not for the frame loop.
    pub fn report(&mut self) -> [Reading; 9] {
        let seen = Seen {
            torso: self.body.torso.is_some(),
            arm: self.body.arm_set(),
        };
        cost::report(&self.m, &self.limits, &mut self.strain, seen)
    }

    // --- limiting -----------------------------------------------------------

    // arm.ts ArmAnatomy.clamp
    //
    // Pull a set of arm directions inside the hard stops, in place.
    //
    // Applied to everything, not only to solved reaches: an authored direction is
    // as capable of naming an impossible pose as a solver is, and a gesture that
    // has to be checked by hand against a table of angles is a gesture that will
    // not be.
    pub fn clamp(
        &mut self,
        side: Side,
        u: &mut Vec3,
        l: &mut Vec3,
        h: &mut Vec3,
        palm_n: Option<&Vec3>,
    ) {
        self.side(side);

        // --- shoulder: how far it may lift, in the plane it lifted in -----------
        let (theta, plane) = self.shoulder(side, u);
        let ceil = elevation_ceiling(plane, &self.limits.shoulder.elevation);
        if theta > ceil.max {
            let p = plane;
            let st = sin(ceil.max);
            let ct = cos(ceil.max);
            u.copy(self.up())
                .multiply_scalar(-ct)
                .add_scaled_vector(&self.lateral, st * cos(p))
                .add_scaled_vector(self.fwd(), st * sin(p))
                .normalize();
        }

        self.clamp_elbow(u, l);
        self.clamp_wrist(side, l, h, palm_n);

        // --- and last, out of its own chest -------------------------------------
        //
        // Last because it outranks the rest. The elevation ceiling and the trunk
        // disagree constantly — the ceiling drops toward the midline precisely
        // because the ribcage is there, so cutting elevation at a plane that points
        // across the body is a rotation *into* the chest. Whichever of the two runs
        // second wins, and the trunk has to be the one that does: an arm at an odd
        // elevation is a pose, an arm inside the ribcage is a hole in the character.
        //
        // Run here because it outranks the angular limits: the escape may leave a
        // joint over its stop, and that is the trade being made. The panel reports
        // it, so a pose bought at that price is visible rather than silent.
        let lateral = self.lateral;
        self.body.clear(u, Some(l), Some(h), &lateral, false);
    }

    // arm.ts ArmAnatomy.face
    //
    // The face's skin, for the fingers. See `FaceSurface`.
    pub fn face(&self) -> Option<&FaceSurface> {
        self.body.head.as_ref()?.face.as_ref()
    }

    /// The face's skin, for queries that use its scratch.
    pub fn face_mut(&mut self) -> Option<&mut FaceSurface> {
        self.body.head.as_mut()?.face.as_mut()
    }

    // arm.ts ArmAnatomy.surface
    //
    // Move a world point out to the body's surface, in place. See `BodyVolumes::surface`.
    pub fn surface(&mut self, p: &mut Vec3) -> f64 {
        self.body.surface(p)
    }

    // arm.ts ArmAnatomy.captureVolumeFrame
    //
    // Capture the current trunk and head frames for one clearance query batch.
    pub fn capture_volume_frame(&self, out: &mut BodyVolumeFrame) {
        self.body.capture_volume_frame(out);
    }

    // arm.ts ArmAnatomy.sampleVolumeClearances
    //
    // Sample signed torso and head clearances against a previously captured frame.
    pub fn sample_volume_clearances(
        &mut self,
        frame: &BodyVolumeFrame,
        p: &Vec3,
        out: &mut [BodyClearance; 2],
    ) {
        self.body.sample_volume_clearances(frame, p, out);
    }

    // arm.ts ArmAnatomy.clearHand
    //
    // Re-run the hand's escape alone, after something downstream has moved it.
    //
    // The rig layer re-bounds the wrist once the roll is settled, against the palm
    // the arm actually reached rather than the one the pose asked for — and that
    // runs after the clamp, so it can put a hand straight back into the face it
    // was just lifted off. It did: the three poses still reporting contact were
    // all hand-only, all of them past the wrist, and all of them cleared before
    // this second bound undid it.
    //
    // Only the hand moves, about the wrist, so nothing above it is disturbed and
    // the caller's already-posed arm stays valid.
    pub fn clear_hand(
        &mut self,
        side: Side,
        u: &mut Vec3,
        l: Option<&mut Vec3>,
        h: Option<&mut Vec3>,
    ) -> bool {
        self.side(side);
        let lateral = self.lateral;
        self.body.clear(u, l, h, &lateral, true)
    }

    // arm.ts ArmAnatomy.clampElbow
    //
    // Bound the elbow's flexion, and the direction it bent in, in place.
    fn clamp_elbow(&mut self, u: &Vec3, l: &mut Vec3) {
        let (up, fwd) = (*self.up(), *self.fwd());
        let mut reference = Vec3::default();
        humeral_reference(u, &up, &fwd, &mut reference);
        let mut perp = Vec3::default();
        lateral_reference(u, &reference, &up, &fwd, &self.lateral, &mut perp);
        let ll = &self.limits;
        let mut flex = acos(clamp(u.dot(l), -1.0, 1.0));
        let mut bend = *l;
        bend.add_scaled_vector(u, -bend.dot(u));
        // Below a usable bend the rotation is not measured, so it must not be
        // corrected either — rebuilding the forearm from a noisy angle would swing
        // a nearly straight arm sideways to satisfy a number that means nothing.
        if flex > 0.26 && bend.length_sq() > 1e-10 {
            bend.normalize();
            let rot = atan2(bend.dot(&perp), bend.dot(&reference));
            let cf = clamp_dof(flex, &ll.elbow.flexion);
            // The stops close in over the band the reading is trusted over. Applied
            // whole the moment the bend crossed it, they swung the forearm a quarter
            // turn in one frame on every reach that lifted out of a hanging arm.
            let [lo, hi] = ll.shoulder.rotation.max;
            let open = 1.0 - rotation_trust(cf);
            let cr = clamp(rot, lo - (PI + lo) * open, hi + (PI - hi) * open);
            if cf != flex || cr != rot {
                flex = cf;
                bend.copy(&reference)
                    .multiply_scalar(cos(cr))
                    .add_scaled_vector(&perp, sin(cr));
                l.copy(u)
                    .multiply_scalar(cos(flex))
                    .add_scaled_vector(&bend, sin(flex))
                    .normalize();
            }
        } else if flex > ll.elbow.flexion.max[1] {
            // Folded straight back onto the upper arm with no bend direction at all.
            l.copy(u);
        }
    }

    // arm.ts ArmAnatomy.clampWrist
    //
    // Pull the hand inside the wrist's stops, in place.
    //
    // Separate from `clamp` because it has to be able to run twice. The split of a
    // wrist bend into flexion and deviation is taken in the palm's frame, and the
    // palm is not known when the rest of the arm is bounded: which way it faces is
    // decided by the roll, and the roll is solved during the aim. So the first run
    // bounds the wrist against the palm the pose asked for, and the caller runs it
    // again against the palm the arm actually ended up with.
    //
    // Without the second run the two disagree by however much of the roll the arm
    // could not deliver, and a bend bounded as 40 degrees of flexion comes out as
    // 80 degrees of deviation against a limit of 20 — clamped, reported as
    // over-range, and both statements true of different poses.
    pub fn clamp_wrist(&mut self, side: Side, l: &Vec3, h: &mut Vec3, palm_n: Option<&Vec3>) {
        self.side(side);
        let ll = &self.limits;
        let mut swing = *h;
        swing.add_scaled_vector(l, -swing.dot(l));
        let theta = acos(clamp(l.dot(h), -1.0, 1.0));
        if swing.length_sq() < 1e-10 || theta < 1e-4 {
            return;
        }
        swing.normalize();
        let Some(palm_n) = palm_n else {
            // Palm unconstrained, so the forearm rolls until the bend is flexion and
            // only the flexion limit applies. Bounding it against deviation as well
            // would clamp a wrist for a rotation it was never going to have to make.
            let cap = ll.wrist.flexion.max[1];
            if theta <= cap {
                return;
            }
            h.copy(l)
                .multiply_scalar(cos(cap))
                .add_scaled_vector(&swing, sin(cap))
                .normalize();
            return;
        };
        let mut n = *palm_n;
        n.add_scaled_vector(l, -n.dot(l));
        if n.length_sq() < 1e-10 {
            return;
        }
        n.normalize();
        let mut rad = Vec3::default();
        rad.cross_vectors(&n, l)
            .multiply_scalar(self.radial_sign[side as usize])
            .normalize();
        let f = theta * swing.dot(&n);
        let dv = theta * swing.dot(&rad);
        let cf = clamp_dof(f, &ll.wrist.flexion);
        let cd = clamp_dof(dv, &ll.wrist.deviation);
        if cf == f && cd == dv {
            return;
        }
        let mag = hypot(&[cf, cd]);
        if mag < 1e-6 {
            h.copy(l);
            return;
        }
        let mut axis = n;
        axis.multiply_scalar(cf / mag)
            .add_scaled_vector(&rad, cd / mag);
        h.copy(l)
            .multiply_scalar(cos(mag))
            .add_scaled_vector(&axis, sin(mag))
            .normalize();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod battery;
