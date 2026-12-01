//! `rig/finger-clearance.ts`: hand frames and finger clearance.
//!
//! `handFrame` builds the orthonormal frame a hand's pointing direction and palm
//! normal make. `FingerClearance` records the shape a hand's fingers take in that
//! frame, and keeps them off the face by turning the hand and curling fingers.
//!
//! The TS module scratch, shared by every instance and both hands, is written before it is read
//! in every call, so it is local here. The TS reads the rig's `fingerClearance(side)` through a
//! callback; it depends on the profile alone, so construction takes it once per side.

use super::hand_geometry::FINGER_TIP_EXTENSION;
use super::hands::{FingerSpec, Hands};
use crate::anatomy::arm::ArmAnatomy;
use crate::anatomy::joints::JointTable;
use crate::math::f::{js_max, js_min};
use crate::math::{Mat3, Quat, Vec3, clamp};
use crate::profile::{ArmSlot, BoneSlot, Finger, Profile, Side};
use crate::scene::graph::Graph;

// finger-clearance.ts handFrame
//
// The frame a hand's pointing direction and palm normal make, as columns:
// pointing, palm, and their cross. Null when the two are parallel. Normalises
// `point` in place.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
pub fn hand_frame<'m>(point: &mut Vec3, palm: &Vec3, out: &'m mut Mat3) -> Option<&'m mut Mat3> {
    if !(point.length_sq() > 1e-12) {
        return None;
    }
    let x = *point.normalize();
    let mut y = *palm;
    y.add_scaled_vector(&x, -palm.dot(&x));
    if y.length_sq() < 1e-8 {
        return None;
    }
    y.normalize();
    let mut z = Vec3::default();
    z.cross_vectors(&x, &y);
    Some(out.set(x.x, y.x, z.x, x.y, y.y, z.y, x.z, y.z, z.z))
}

/// Turns per hand per frame: the later ones catch a finger an earlier one brought in.
const FINGER_PASSES: usize = 3;
/// Damping on the fingers' turn, in squared finger half-thicknesses.
const FINGER_DAMP: f64 = 0.01;

// finger-clearance.ts fingerTurnMax
//
// Most a hand turns in a frame to clear its fingers: the span of the wrist's
// narrowest comfortable range. A correction, not a pose — a hand set inside the
// face needs its arm moved, and turned further it only folded the wrist.
fn finger_turn_max(joints: &JointTable) -> f64 {
    joints.wrist.deviation.free[1] - joints.wrist.deviation.free[0]
}

/// Trial flexion that measures a curl's lever on a finger's points.
const FINGER_CURL_PROBE: f64 = 0.05;

/// One point of a finger left in the face: where it was, which way out, how far in, which point.
#[derive(Clone, Copy, Debug, Default)]
struct Pressed {
    p: Vec3,
    n: Vec3,
    d: f64,
    i: usize,
}

/// What a clearance call needs of the rig besides the clearance itself.
pub struct FingerRig<'a> {
    pub p: &'a Profile,
    pub joints: &'a JointTable,
    pub hands: &'a Hands,
    pub rest_of: &'a dyn Fn(u32) -> Quat,
}

/// Keeps a hand's fingers off the face and records the shape they take.
#[derive(Clone, Debug, PartialEq)]
pub struct FingerClearance {
    /// Each hand's fingers as last posed, in its own frame. See `fingerShape`.
    finger_shape: [Vec<Vec3>; 2],
    /// The frame each hand reached when its shape was recorded. See `fingerFrame`.
    finger_frame: [Mat3; 2],
    palm_local: [Option<Vec3>; 2],
    /// `fingerClearance(side)`, per [`Side`].
    clearance: [f64; 2],
    /// The per-frame turn cap, from the joint table the avatar's anatomy uses.
    pub turn_max: f64,
    /// The amounts `curlClearOfFace` ended at.
    spec: FingerSpec,
}

/// The most points `note_fingers` records for one hand: each resolved finger's joints and tip.
fn shape_bound(p: &Profile, side: Side) -> usize {
    Finger::ALL
        .iter()
        .map(|&f| p.finger(f, side).len())
        .filter(|&len| len > 0)
        .map(|len| len + 1)
        .sum()
}

impl FingerClearance {
    // finger-clearance.ts FingerClearance.constructor
    //
    // The shapes are sized once for every point `note_fingers` can record, so noting never
    // allocates.
    pub fn new(
        p: &Profile,
        hands: &Hands,
        anat: &ArmAnatomy,
        finger_clearance: impl Fn(Side) -> f64,
    ) -> FingerClearance {
        FingerClearance {
            finger_shape: Side::BOTH.map(|side| Vec::with_capacity(shape_bound(p, side))),
            finger_frame: [Mat3::default(); 2],
            palm_local: *hands.palm_local(),
            clearance: [finger_clearance(Side::L), finger_clearance(Side::R)],
            turn_max: finger_turn_max(&anat.limits),
            spec: [None; 5],
        }
    }

    // finger-clearance.ts FingerClearance.fingerShape
    //
    // The fingers as last posed, in the frame the hand reached. See `Rig.fingerShape`.
    pub fn finger_shape(&self, side: Side) -> &[Vec3] {
        &self.finger_shape[side as usize]
    }

    // finger-clearance.ts FingerClearance.fingerFrame
    //
    // The frame the hand reached when `fingerShape` was recorded. See `Rig.fingerFrame`.
    pub fn finger_frame(&self, side: Side) -> &Mat3 {
        &self.finger_frame[side as usize]
    }

    // finger-clearance.ts FingerClearance.curlClearOfFace
    //
    // Pose the fingers of `spec` clear of the face, returning the amounts they
    // ended at.
    pub fn curl_clear_of_face(
        &mut self,
        rig: &FingerRig,
        graph: &mut Graph,
        anat: &mut ArmAnatomy,
        side: Side,
        spec: &FingerSpec,
        spread: &FingerSpec,
    ) -> FingerSpec {
        for finger in Finger::ALL {
            self.spec[finger as usize] = Some(spec[finger as usize].unwrap_or(0.0));
        }
        self.clear_fingers(rig, graph, anat, side, spec, spread);
        self.spec
    }

    // finger-clearance.ts FingerClearance.noteFingers
    pub fn note_fingers(&mut self, p: &Profile, graph: &mut Graph, side: Side) {
        let hand = p.bone(BoneSlot::arm(ArmSlot::Hand, side));
        let (Some(hand), Some(palm)) = (hand, self.palm_local[side as usize]) else {
            return;
        };
        // The fingers are where the reached bones put them, even if the requested
        // direction and palm could not pass the wrist limits. Using the request as
        // the inverse frame made this shape carry the clamp error into `clearFace`
        // and feed it back into the next hand placement.
        let parent = graph.world_quaternion(hand);
        let mut g = p.rest_dir[BoneSlot::arm(ArmSlot::Hand, side) as usize]
            .expect("a resolved hand has a rest direction");
        g.apply_quaternion(&parent);
        let mut n = palm;
        n.apply_quaternion(&parent);
        let mut frame = Mat3::default();
        let Some(f) = hand_frame(&mut g, &n, &mut frame) else {
            return;
        };
        self.finger_frame[side as usize].copy(f);
        f.transpose();
        let f = *f;
        let w = graph.world_position(hand);
        let out = &mut self.finger_shape[side as usize];
        let mut k = 0;
        for finger in Finger::ALL {
            let chain = p.finger(finger, side);
            if chain.is_empty() {
                continue;
            }
            for i in 0..=chain.len() {
                let Some(point) = finger_point(graph, chain, i) else {
                    continue;
                };
                if k == out.len() {
                    out.push(Vec3::default());
                }
                out[k].copy(&point).sub(&w).apply_matrix3(&f);
                k += 1;
            }
        }
        out.truncate(k);
    }

    // finger-clearance.ts FingerClearance.clearFingers
    //
    // Keep the fingers out of the face: turn the hand about the wrist, and curl a
    // finger the turn could not free.
    //
    // The arm's escape ends the hand at the palm's contact point, deliberately —
    // see `HAND_CONTACT` — so the fingers past it went wherever the hand pointed:
    // a hand turning from behind the ear to the mouth swept them through the
    // cheek, and curled knuckles beside a cheek sank into it. Each joint and the
    // tip is held half a finger's thickness off the skin, that thickness taken
    // from the avatar's own knuckle pitch. Only the hand and its fingers move, so
    // the arm above them, and everything it reported, stands.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    fn clear_fingers(
        &mut self,
        rig: &FingerRig,
        graph: &mut Graph,
        anat: &mut ArmAnatomy,
        side: Side,
        spec: &FingerSpec,
        spread: &FingerSpec,
    ) {
        let p = rig.p;
        let hand = p.bone(BoneSlot::arm(ArmSlot::Hand, side));
        let clear = self.clearance[side as usize];
        let parent = hand.and_then(|hand| graph.parent_of(hand));
        let (Some(face), Some(hand), Some(parent)) = (anat.face_mut(), hand, parent) else {
            return;
        };
        if !(clear > 0.0) {
            return;
        }
        let damp = FINGER_DAMP * clear * clear;
        face.refresh(graph);
        graph.update_world_matrix(hand, true, true, false);
        let w = graph.world_position(hand);
        let mut turned = 0.0;
        let mut pass = 0;
        while pass < FINGER_PASSES && turned < self.turn_max {
            // One small turn for every finger that is in, solved together. Pushing
            // the worst one alone pressed the next one in: fingers kissed to the lips
            // touch skin that faces several ways, and the hand rocked between them.
            // Each point gains (w x r).n = w.(r x n) along its normal; least squares
            // over that, damped so a point straight down the lever does not throw it.
            let mut a = Mat3::default();
            a.set(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
            let mut b = Vec3::default();
            b.set(0.0, 0.0, 0.0);
            let mut any = false;
            let mut n = Vec3::default();
            for f in Finger::ALL {
                let chain = p.finger(f, side);
                if chain.is_empty() {
                    continue;
                }
                for i in 0..=chain.len() {
                    let Some(point) = finger_point(graph, chain, i) else {
                        continue;
                    };
                    let d = face.shortfall(&point, clear, &mut n);
                    if d <= 0.0 {
                        continue;
                    }
                    any = true;
                    let mut g = point;
                    g.sub(&w).cross(&n);
                    let e = &mut a.elements;
                    e[0] += g.x * g.x;
                    e[1] += g.y * g.x;
                    e[2] += g.z * g.x;
                    e[3] += g.x * g.y;
                    e[4] += g.y * g.y;
                    e[5] += g.z * g.y;
                    e[6] += g.x * g.z;
                    e[7] += g.y * g.z;
                    e[8] += g.z * g.z;
                    b.add_scaled_vector(&g, d);
                }
            }
            if !any {
                return;
            }
            let e = &mut a.elements;
            e[0] += damp;
            e[4] += damp;
            e[8] += damp;
            let axis = b.apply_matrix3(a.invert());
            let angle = axis.length();
            if !(angle > 1e-6) {
                break;
            }
            let turn = js_min(angle, self.turn_max - turned);
            turned += turn;
            let mut world_turn = Quat::default();
            world_turn.set_from_axis_angle(axis.divide_scalar(angle), turn);
            // A world turn about the wrist, put into the hand's own parent space.
            let parent_q = graph.world_quaternion(parent);
            let mut local = parent_q;
            local.invert().multiply(&world_turn).multiply(&parent_q);
            let mut q = graph.local_quaternion(hand);
            q.premultiply(&local);
            graph.set_local_quaternion(hand, &q);
            graph.update_world_matrix(hand, false, true, false);
            pass += 1;
        }

        // What the turn left in: fingers pressed on skin facing opposite ways, the
        // tip under the jaw and the knuckles at the cheek. A finger gives to what
        // it is pushed into, so each one left in curls or straightens on its own,
        // least squares over its points, between straight and its full flexion.
        for f in Finger::ALL {
            self.spec[f as usize] = Some(spec[f as usize].unwrap_or(0.0));
        }
        let mut pressed = [Pressed::default(); 5];
        for _ in 0..FINGER_PASSES {
            let mut moved = false;
            for f in Finger::ALL {
                let chain = p.finger(f, side);
                let from = self.spec[f as usize].unwrap_or(0.0);
                let lo = js_min(from, 0.0) - from;
                let hi = js_max(from, 1.0) - from;
                if chain.is_empty() {
                    continue;
                }
                let mut n = 0;
                let mut i = 0;
                while i <= chain.len() && n < pressed.len() {
                    if let Some(point) = finger_point(graph, chain, i) {
                        let q = &mut pressed[n];
                        q.p = point;
                        q.d = face.shortfall(&q.p, clear, &mut q.n);
                        if q.d > 0.0 {
                            q.i = i;
                            n += 1;
                        }
                    }
                    i += 1;
                }
                if n == 0 {
                    continue;
                }
                // The curl's lever on each point, by a small trial flexion.
                self.spec[f as usize] = Some(from + FINGER_CURL_PROBE);
                rig.hands
                    .curl_hand(p, rig.joints, graph, rig.rest_of, side, &self.spec, spread);
                graph.update_world_matrix(hand, false, true, false);
                let mut num = 0.0;
                let mut den = damp;
                for q in &pressed[..n] {
                    let mut point = finger_point(graph, chain, q.i).expect("a point found before");
                    let j = point.sub(&q.p).dot(&q.n) / FINGER_CURL_PROBE;
                    num += j * q.d;
                    den += j * j;
                }
                self.spec[f as usize] = Some(from + clamp(num / den, lo, hi));
                rig.hands
                    .curl_hand(p, rig.joints, graph, rig.rest_of, side, &self.spec, spread);
                graph.update_world_matrix(hand, false, true, false);
                if self.spec[f as usize] != Some(from) {
                    moved = true;
                }
            }
            if !moved {
                return;
            }
        }
    }
}

// finger-clearance.ts FingerClearance.fingerPoint
//
// Point `i` of a finger chain, the last one past its last bone: the tip has no
// bone, so the last segment is carried on, as `limb` estimates it.
fn finger_point(graph: &mut Graph, chain: &[u32], i: usize) -> Option<Vec3> {
    if i < chain.len() {
        return Some(graph.world_position(chain[i]));
    }
    if chain.len() < 2 {
        return None;
    }
    let mut out = graph.world_position(chain[i - 1]);
    let mut t = out;
    t.sub(&graph.world_position(chain[i - 2]));
    out.add_scaled_vector(&t, FINGER_TIP_EXTENSION);
    Some(out)
}

#[cfg(test)]
mod tests;

/// `tests/corpora/rig-b-battery`: the TS finger, hand-geometry, clearance and arm-configuration
/// modules on the base avatar through a fixed run of their calls, replayed step by step on the
/// port. The recording is a fixed golden.
#[cfg(test)]
mod battery;
