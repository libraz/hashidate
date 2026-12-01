//! The rig, ported from `src/engine/rig/`: one module per TS file, and `rig.ts`'s `Rig` here.
//!
//! The TS `Rig` holds the profile and reaches the scene through its bones; this one owns the
//! numeric profile and its collaborators, and takes the [`Graph`] with every call that reads or
//! writes a node. Every update the TS makes is made here, in the same order. Its per-side records
//! are fixed arrays, so a frame allocates nothing: the TS allocations (the leg set of
//! `transportTopologySupported`, the clavicle clone of `tryStaticAimArm`, the curl spread of
//! `curlFinger`) are stack values, and `measure` returns the readings' numbers while the labels
//! stay in TS. The constrained driver's environment is always the native one, so the TS checks
//! that it was not replaced reduce to the driver being present. A side commit is passed by value
//! (`ArmFrameSideCommit`), carrying the two fields of the plan output the commit reads; a refusal
//! the TS throws or reports as text is a code. `lastAcceptedHandPose` is the capture scratch,
//! as in TS, flagged present when the last capture succeeded.

pub mod arm_chain;
pub mod arm_configuration;
pub mod arm_driver;
pub mod arm_path;
pub mod arm_qp;
pub mod arm_route;
pub mod arm_twists;
pub mod elbow;
pub mod finger_axes;
pub mod finger_clearance;
pub mod girdle;
pub mod hand_geometry;
pub mod hands;
pub mod legs;
pub mod point;
pub mod reach;
pub mod skeleton;
pub mod spine;

use crate::anatomy::arm::ArmAnatomy;
use crate::anatomy::cost::Reading;
use crate::anatomy::joints::{FINGER_WIDTH, HAND_CONTACT, JointTable};
use crate::math::f::{hypot3, js_max};
use crate::math::{Mat3, Mat4, Quat, Vec3, clamp, lerp};
use crate::profile::{ArmSlot, BoneSlot, Finger, Profile, Side};
use crate::scene::graph::{Graph, NO_NODE, Parent};
use arm_chain::{ArmChain, ArmChainPort};
use arm_configuration::{ArmConfiguration, ArmForwardContext, ArmForwardResult};
use arm_driver::{
    ArmDriver, ArmDriverAcceptedSnapshot, DriverInput, DriverOutput, DriverRefusal,
    FRAME_TOLERANCE, positive_conformal_scale,
};
use arm_path::plan::ArmPathStatus;
use arm_twists::ArmTwists;
use elbow::{ElbowContext, ElbowSearch};
use finger_axes::FingerAxes;
use finger_clearance::{FingerClearance, FingerRig, hand_frame};
use girdle::ShoulderGirdle;
use hand_geometry::{
    HandContact, HandContactCalibration, HandGeometrySample, capture_hand_contact_geometry,
    make_hand_geometry_sample, sample_hand_contact, sample_hand_geometry,
};
use hands::{FingerSpec, Hands};
use legs::GroundedLegs;
use point::{PointRequest, PointSolver};
use reach::{ArmSolution, ReachLinks, length, solve_reach};
use skeleton::SkeletonRefresh;
use spine::{OffsetSlot, SpineOffsets};

/// The avatar's root, the first node of the table.
const ROOT: u32 = 0;

/// A node's current world matrix as bits, so `-0` and `0` count as different.
fn world_bits(graph: &Graph, node: u32) -> [u64; 16] {
    graph.current_matrix_world(node).elements.map(f64::to_bits)
}

/// The bones the body snapshot holds, in the TS `BODY_SNAPSHOT_SLOTS` order.
const BODY_SNAPSHOT_SLOTS: [BoneSlot; 7] = [
    BoneSlot::Hips,
    BoneSlot::Spine,
    BoneSlot::Chest,
    BoneSlot::Neck,
    BoneSlot::Head,
    BoneSlot::ShoulderL,
    BoneSlot::ShoulderR,
];

/// The links below the clavicle, in [`ArmSlot`] order.
const ARM_LINKS: [ArmSlot; 3] = [ArmSlot::UpperArm, ArmSlot::LowerArm, ArmSlot::Hand];

/// The small body context reconstructed for each arm feasibility sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RigBodyPoseSnapshot {
    /// Per `BODY_SNAPSHOT_SLOTS`: present where that bone was resolved at construction.
    pub slots: [Option<Quat>; 7],
    pub hips_position: Vec3,
    /// Signed authored jump translation; the foot solver clamps its anchor lift.
    pub rise: f64,
    /// Radians about world up the skeleton is turned; the slots hold the pre-turn pelvis.
    pub turn: f64,
}

/// One side of `commitArmFrame`. Of the TS plan output the commit reads `q` and `forward` only,
/// and those two are what it carries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmFrameSideCommit {
    pub q: [f64; 7],
    pub forward: ArmForwardResult,
    pub context: ArmForwardContext,
    pub curls: FingerSpec,
    pub spread: FingerSpec,
}

/// One side of the default pose Body may install before its first frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StandingArmPose {
    pub shoulder: Vec3,
    pub upper_arm: Vec3,
    pub lower_arm: Vec3,
    pub hand: Vec3,
    pub palm: Vec3,
    pub curls: FingerSpec,
    pub spread: FingerSpec,
}

/// The last displayed arm frame, in the character coordinates Body follows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AcceptedArmState {
    /// Per [`ArmSlot`].
    pub directions: [[f64; 3]; 4],
    pub palm: [f64; 3],
    /// Per [`Finger`].
    pub curls: [f64; 5],
    pub spread: [f64; 5],
    pub forearm_roll: f64,
}

/// `HandSensePose` as the rig captures it, every field written.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandSensePose {
    pub knuckle: Vec3,
    pub palm: Vec3,
    pub forearm: Vec3,
    pub index: Vec3,
    pub little: Vec3,
}

/// One side's hand-contact prediction: what `predictHandContact` lends out.
#[derive(Clone, Debug, PartialEq)]
pub struct ContactPrediction {
    pub calibration: HandContactCalibration,
    /// The TS `shape` is its points' positions.
    pub sample: HandGeometrySample,
    pub contact: Vec3,
    pub bind_frame: Mat3,
}

/// Why one side's constrained arm solver is off; the TS line is `${side}: ${reason}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmSolverOffReason {
    /// "no palm frame (fingers unresolved)"
    NoPalmFrame,
    /// The driver's own refusal.
    Refused(DriverRefusal),
    /// "rest arm pose unreadable"
    RestPoseUnreadable,
    /// "rest arm pose outside the calibrated model"
    RestPoseOutsideModel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmSolverOff {
    pub side: Side,
    pub reason: ArmSolverOffReason,
}

/// Why turning the limits back on refused. The TS throws "Could not restore a feasible arm
/// pose; anatomical limits remain disabled."
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitsRefusal {
    NoFeasiblePose,
}

/// The world frames one side's calibration was captured in, with their scales.
#[derive(Clone, Copy, Debug)]
struct ArmFrameSnapshot {
    carriers: [(Parent, f64); 6],
    len: usize,
    valid: bool,
}

impl Default for ArmFrameSnapshot {
    fn default() -> Self {
        ArmFrameSnapshot {
            carriers: [(Parent::Node(ROOT), 0.0); 6],
            len: 0,
            valid: false,
        }
    }
}

/// The pelvis around the last plant: what it was handed and what the plant left.
#[derive(Clone, Copy, Debug, Default)]
struct PlantRecord {
    pre_plant_hips: Vec3,
    post_plant_hips: Vec3,
    pre_turn_hips_q: Quat,
    post_turn_hips_q: Quat,
}

/// How often the rig refreshed the scene: full passes over the root (its own and the one
/// `GroundedLegs.apply` starts with) and `SkeletonRefresh.run`s standing in for one.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RigPasses {
    pub full: usize,
    pub skeleton: usize,
}

/// One `ArmTwists` call the rig made: `accept` or `stage`, and the side.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TwistCall {
    Accept(Side),
    Stage(Side),
}

/// `restOf`: the rest orientation captured at construction. Every bone that reaches here came
/// out of the profile, so the table always has it; the identity stands in otherwise.
fn rest_quat(rest: &[Option<Quat>], bone: u32) -> Quat {
    rest[bone as usize].unwrap_or_default()
}

/// A full finger record as the `FingerSpec` the TS passes it as.
fn spec_of(values: &[f64; 5]) -> FingerSpec {
    values.map(Some)
}

fn rest_dir(p: &Profile, slot: BoneSlot) -> Vec3 {
    p.rest_dir[slot as usize].expect("a resolved bone has a rest direction")
}

// rig.ts Rig.fingerClearance
//
// How far off the skin a finger's bones are held: half its thickness, from the knuckle pitch.
fn finger_clearance(p: &Profile, side: Side) -> f64 {
    0.5 * FINGER_WIDTH * p.limb[side as usize].pitch.unwrap_or(0.0)
}

// rig.ts Rig.armContext
//
// Give the anatomy model this arm's origin and segment lengths, so it can
// place the arm instead of only pointing it. Needed for the torso clearance,
// which is a question about positions — and about the whole arm, not just the
// elbow: reaching across the body puts both ends of the arm outside the trunk
// and the middle of it inside.
fn arm_context(p: &Profile, graph: &mut Graph, anat: &mut ArmAnatomy, side: Side) -> bool {
    let upper = p.bone(BoneSlot::arm(ArmSlot::UpperArm, side));
    let limb = &p.limb[side as usize];
    let (Some(upper), Some(la)) = (upper, length(limb.upper)) else {
        anat.clear_arm();
        return false;
    };
    graph.update_world_matrix(upper, true, false, false);
    // The hand's collision proxy runs from the wrist to where the hand *touches*
    // — half its length, the middle of the palm — and stops there.
    //
    // It has to stop there, and the number has to be the same one the motion
    // layer backs the wrist off by. A reach places the palm on its anchor, and
    // the anchor is a point on the skin; test any further down the hand and the
    // samples past the contact point are inside the body *by construction*.
    // Testing 60% against a 50% back-off did exactly that, and left the poses
    // that touch the face reading 24 to 43 percent buried with the arm itself
    // completely clear.
    let s = graph.world_position(upper);
    anat.set_arm(
        &s,
        la,
        limb.lower.unwrap_or(0.0),
        limb.tip[Finger::Middle as usize].unwrap_or(0.0) * HAND_CONTACT,
    );
    true
}

// rig.ts Rig.constructor, the humeral front: the humerus's front at rest, in its own space, the
// way the elbow folds.
fn measure_humeral_front(p: &Profile, graph: &mut Graph, side: Side) -> Option<Vec3> {
    let upper = p.bone(BoneSlot::arm(ArmSlot::UpperArm, side))?;
    let chest = p.chest()?;
    let body = p.body?;
    graph.update_world_matrix(upper, true, false, false);
    let mut q = graph.world_quaternion(upper);
    let mut along = rest_dir(p, BoneSlot::arm(ArmSlot::UpperArm, side));
    along.apply_quaternion(&q);
    let mut front = body.forward;
    front.apply_quaternion(&graph.world_quaternion(chest));
    let d = -front.dot(&along);
    front.add_scaled_vector(&along, d);
    if front.length_sq() <= 1e-8 {
        return None;
    }
    q.invert();
    Some(*front.normalize().apply_quaternion(&q))
}

// rig.ts Rig.captureArmFrameMetrics, for one side
fn capture_arm_frame_metrics(p: &Profile, graph: &mut Graph, side: Side) -> ArmFrameSnapshot {
    let mut snapshot = ArmFrameSnapshot::default();
    let chest = p.chest();
    let head = p.bone(BoneSlot::Head).or_else(|| p.bone(BoneSlot::Neck));
    let upper = p.bone(BoneSlot::arm(ArmSlot::UpperArm, side));
    let lower = p.bone(BoneSlot::arm(ArmSlot::LowerArm, side));
    let hand = p.bone(BoneSlot::arm(ArmSlot::Hand, side));
    let parent = upper.and_then(|u| graph.three_parent_of(u));
    let (Some(parent), Some(upper), Some(lower), Some(hand)) = (parent, upper, lower, hand) else {
        return snapshot;
    };
    let node = |b: Option<u32>| b.map(Parent::Node);
    for object in [
        Some(parent),
        node(Some(upper)),
        node(Some(lower)),
        node(Some(hand)),
        node(chest),
        node(head),
    ] {
        let Some(object) = object else {
            continue;
        };
        if snapshot.carriers[..snapshot.len]
            .iter()
            .any(|&(o, _)| o == object)
        {
            continue;
        }
        graph.update_parent_world(object);
        let Some(scale) = positive_conformal_scale(&graph.current_parent_world(object)) else {
            snapshot.valid = false;
            snapshot.len = 0;
            break;
        };
        snapshot.carriers[snapshot.len] = (object, scale);
        snapshot.len += 1;
    }
    snapshot.valid = snapshot.len > 0;
    snapshot
}

// rig.ts Rig.makeArmContext
fn make_arm_context(side: Side) -> ArmForwardContext {
    ArmForwardContext {
        side,
        shoulder: Vec3::default(),
        upper_length: 0.0,
        lower_length: 0.0,
        up: Vec3::default(),
        right: Vec3::default(),
        forward: Vec3::default(),
        upper_parent_world: Quat::default(),
    }
}

// rig.ts Rig.makeBodyPoseSnapshot
fn make_body_pose_snapshot(p: &Profile) -> RigBodyPoseSnapshot {
    RigBodyPoseSnapshot {
        slots: BODY_SNAPSHOT_SLOTS.map(|slot| p.bone(slot).map(|_| Quat::default())),
        ..RigBodyPoseSnapshot::default()
    }
}

// rig.ts Rig.transportUp
//
// World-up metres expressed in the actual hips parent's local frame.
fn transport_up(p: &Profile, graph: &mut Graph) -> Vec3 {
    let mut up = Vec3::new(0.0, 1.0, 0.0);
    if let Some(parent) = p
        .bone(BoneSlot::Hips)
        .and_then(|h| graph.three_parent_of(h))
    {
        graph.update_parent_world(parent);
        let mut inverse = Mat3::default();
        inverse
            .set_from_matrix4(&graph.current_parent_world(parent))
            .invert();
        up.apply_matrix3(&inverse);
    }
    up
}

// rig.ts Rig.captureBodyPose
fn capture_body_pose(
    p: &Profile,
    graph: &mut Graph,
    plant: &PlantRecord,
    out: &mut RigBodyPoseSnapshot,
    rise: f64,
    turn: f64,
) {
    for (k, &slot) in BODY_SNAPSHOT_SLOTS.iter().enumerate() {
        if let (Some(bone), Some(target)) = (p.bone(slot), out.slots[k].as_mut()) {
            *target = graph.local_quaternion(bone);
        }
    }
    out.rise = rise;
    out.turn = turn;
    if let Some(hips) = p.bone(BoneSlot::Hips) {
        // Same for the yaw: the snapshot keeps the pelvis as posed, so replaying
        // the turn does not turn an already-turned pelvis again.
        if out.slots[0].is_some() && graph.local_quaternion(hips).equals(&plant.post_turn_hips_q) {
            out.slots[0] = Some(plant.pre_turn_hips_q);
        }
        // Contact may have corrected the pelvis. Preserve its authored input so
        // retries do not feed a previous leg correction back into the next one.
        let position = graph.local_position(hips);
        out.hips_position = if position.equals(&plant.post_plant_hips) {
            plant.pre_plant_hips
        } else {
            position
        };
        let up = transport_up(p, graph);
        out.hips_position.add_scaled_vector(&up, -out.rise);
    }
}

// rig.ts Rig.writeWorldRotation
fn write_world_rotation(graph: &mut Graph, bone: u32, world: &Quat) {
    match graph.three_parent_of(bone) {
        Some(parent) => {
            graph.update_parent_world(parent);
            let mut local = graph.parent_world_quaternion(parent);
            local.invert().multiply(world);
            graph.set_local_quaternion(bone, &local);
        }
        None => graph.set_local_quaternion(bone, world),
    }
    graph.update_world_matrix(bone, false, true, false);
}

// rig.ts Rig.toAcceptedCharacter
fn to_accepted_character(
    anat: &mut ArmAnatomy,
    graph: &mut Graph,
    p: &Profile,
    out: &mut [f64; 3],
    value: &Vec3,
    side: Side,
) {
    if anat.update(graph) {
        let lateral = if side == Side::R { 1.0 } else { -1.0 };
        out[0] = value.dot(anat.right()) * lateral;
        out[1] = value.dot(anat.up());
        out[2] = value.dot(anat.fwd());
    } else {
        let lateral = if side == Side::L {
            p.side_sign
        } else {
            -p.side_sign
        };
        out[0] = value.x * lateral;
        out[1] = value.y;
        out[2] = value.z;
    }
    let length = hypot3(out[0], out[1], out[2]);
    if length > 1e-12 {
        out[0] /= length;
        out[1] /= length;
        out[2] /= length;
    }
}

// rig.ts Rig.staticPlan
//
// Plan the static request from the accepted pose; the plan is the driver's `output`.
fn static_plan(
    driver: &mut ArmDriver,
    anat: &mut ArmAnatomy,
    context: &ArmForwardContext,
    links: &[Vec3; 3],
) -> bool {
    let palm = driver.request.palm;
    if !driver.configuration_from_pose(context, &links[0], &links[1], &links[2], palm.as_ref()) {
        return false;
    }
    let start = driver.accepted_q;
    let status = driver.plan_from(anat, &start, context, 0.0, false).status;
    if matches!(status, ArmPathStatus::Progress | ArmPathStatus::Settled) {
        return true;
    }
    // A static pose has no temporal path promise; if the optimization cannot
    // move, or stops short at a box minimum, test the exact inverse request as
    // a complete endpoint.
    let target = driver.target_q;
    driver.restore_endpoint_from(anat, &target, context, 0.0, false)
}

/// The rig's side of `ArmChain`: its clock, limiter switch, rest map, roll tables and helpers.
struct RigChainPort<'a> {
    p: &'a Profile,
    rest: &'a [Option<Quat>],
    dt: f64,
    limits: bool,
    fore_roll: &'a mut [f64; 2],
    upper_roll: &'a mut [f64; 2],
    twists: Option<&'a mut ArmTwists>,
    #[cfg(test)]
    twist_calls: &'a mut Vec<TwistCall>,
}

impl ArmChainPort for RigChainPort<'_> {
    fn dt(&self) -> f64 {
        self.dt
    }

    fn limits_enabled(&self) -> bool {
        self.limits
    }

    fn arm_context(&mut self, graph: &mut Graph, anat: &mut ArmAnatomy, side: Side) -> bool {
        arm_context(self.p, graph, anat, side)
    }

    fn rest_of(&self, bone: u32) -> Quat {
        rest_quat(self.rest, bone)
    }

    fn record_rolls(&mut self, side: Side, fore: f64, humeral: f64) {
        self.fore_roll[side as usize] = fore;
        self.upper_roll[side as usize] = humeral;
    }

    fn stage_twists(&mut self, graph: &mut Graph, side: Side) {
        if let Some(twists) = self.twists.as_mut() {
            twists.stage(graph, side);
            #[cfg(test)]
            self.twist_calls.push(TwistCall::Stage(side));
        }
    }
}

/// The rig's side of `ArmChain`, borrowing the rig's fields apart from the chain and anatomy.
macro_rules! chain_port {
    ($rig:ident) => {
        RigChainPort {
            p: &$rig.p,
            rest: &$rig.rest,
            dt: $rig.dt,
            limits: $rig.limits_enabled,
            fore_roll: &mut $rig.fore_roll,
            upper_roll: &mut $rig.upper_roll,
            twists: $rig.arm_twists.as_mut(),
            #[cfg(test)]
            twist_calls: &mut $rig.twist_calls,
        }
    };
}

/// The rig's side of `ElbowSearch`: the reach, the arm context and the clock.
struct RigElbowPort<'a> {
    p: &'a Profile,
    joints: &'a JointTable,
    dt: f64,
}

impl ElbowContext for RigElbowPort<'_> {
    fn solve_reach(
        &mut self,
        graph: &mut Graph,
        anat: &mut ArmAnatomy,
        side: Side,
        target_world: &Vec3,
        angle: f64,
        out: &mut ReachLinks,
        framed: bool,
    ) -> bool {
        solve_reach(
            self.p,
            self.joints,
            graph,
            anat,
            side,
            target_world,
            angle,
            out,
            Some(framed),
        )
    }

    fn arm_context(&mut self, graph: &mut Graph, anat: &mut ArmAnatomy, side: Side) -> bool {
        arm_context(self.p, graph, anat, side)
    }

    fn dt(&self) -> f64 {
        self.dt
    }
}

/// Bone layer.
///
/// Poses are expressed as *world-space direction targets* for each limb rather
/// than local Euler angles. Rest orientations differ wildly between avatars, so
/// "point the forearm down and slightly forward" ports across rigs while
/// "rotate 72 degrees about local X" does not.
///
/// Per frame the caller resets to the rest pose, stacks additive offsets for the
/// spine chain, then aims the arm chains parent-first.
///
/// What is here is the arm: aiming a chain, keeping it inside its anatomical
/// stops, and spending the roll that turns a palm over. The five questions that
/// are not the arm's are beside it — `spine` for the additive half of a
/// frame, `hands` for the fingers, `elbow` for where the elbow goes once a
/// wrist position is fixed, `girdle` for the clavicle's turn that makes the
/// arm room, and `point` for turning a fingertip bearing into a wrist
/// target. `legs` adds optional standing contact before those arm targets
/// are solved, so a pelvis correction also moves their reach origins.
pub struct Rig {
    pub p: Profile,
    arm_twists: Option<ArmTwists>,
    /// bone -> rest quaternion, per node; `None` for a node the profile does not name.
    pub rest: Vec<Option<Quat>>,
    /// The rest map's bones in the order the TS map holds them, which `reset` walks.
    rest_nodes: Vec<u32>,

    pub anat: ArmAnatomy,
    pub joints: JointTable,

    /// The additive half of a frame: spine and eyes. See `spine`.
    spine: SpineOffsets,
    /// The clavicle's room-making turn. See `girdle`.
    girdle: ShoulderGirdle,
    /// Optional standing legs: foot contact is solved before the arms.
    legs: Option<GroundedLegs>,
    /// The pass that stands in for a full one once only bones have moved; see `skeleton_only`.
    skeleton: SkeletonRefresh,
    /// The root's world, bit for bit, as the last full replayed refresh left it; see
    /// `refresh_scene_once`.
    replayed_root: Option<[u64; 16]>,
    /// The fingers, which are curled rather than aimed. See `hands`.
    hands: Hands,
    /// Fingers held off the face, and the shape they last took. See `finger_clearance`.
    fingers: FingerClearance,
    /// The arm's bone writes, roll budget and limiter slew. See `arm_chain`.
    chain: ArmChain,
    /// Where the elbow goes once a wrist position is fixed. See `elbow`.
    elbow: ElbowSearch,
    /// A bearing, back-solved into an arm. See `point`.
    point: PointSolver,

    limits_enabled: bool,
    /// Seconds since the last frame, for the limiter's slew. Written by the body
    /// layer at the top of its own update; a caller that poses the rig by hand and
    /// never sets it gets the nominal frame, which is what a single-shot pose
    /// wants anyway.
    pub dt: f64,

    /// The humerus's front at rest, in its own space: the way the elbow folds.
    humeral_front: [Option<Vec3>; 2],
    contact_prediction: [Option<ContactPrediction>; 2],
    /// Why the constrained arm solver is off, one entry per side whose arm bones
    /// resolved but built no driver. It needs both sides, so any entry here means
    /// both arms run the legacy chain.
    pub arm_solver_off: Vec<ArmSolverOff>,
    arm_drivers: [Option<ArmDriver>; 2],
    arm_frame_snapshots: [ArmFrameSnapshot; 2],
    arm_continuation_ready: bool,
    /// Each side's reusable FK frame, which `armForwardContext` refreshes and returns.
    pub(crate) arm_contexts: [ArmForwardContext; 2],
    /// Whether the last capture of each side's hand succeeded; the pose is `hand_pose`.
    accepted_hand_pose: [bool; 2],
    hand_pose: [HandSensePose; 2],
    accepted_arm_state: [AcceptedArmState; 2],
    body_initialization_state: [AcceptedArmState; 2],
    posed_curls: [[f64; 5]; 2],
    posed_spread: [[f64; 5]; 2],
    accepted_body_pose: RigBodyPoseSnapshot,
    proposed_body_pose: RigBodyPoseSnapshot,
    external_arm_revision: u64,
    standing_bootstrap_claimed: bool,
    accepted_rise: f64,
    accepted_turn: f64,
    last_plant_success: bool,
    plant: PlantRecord,
    /// `readActualArmPose`: the posed upper arm, forearm, hand and palm directions.
    actual: [Vec3; 4],
    static_bounded_configuration: ArmConfiguration,
    static_q: [f64; 7],
    /// The accepted driver states a static operation or a re-seed rolls back to.
    driver_snapshots: [ArmDriverAcceptedSnapshot; 2],

    /// Total pronation, both bones.
    pub fore_roll: [f64; 2],
    /// Axial twist given to the humerus.
    pub upper_roll: [f64; 2],

    #[cfg(test)]
    pub(crate) passes: RigPasses,
    /// Sides whose evaluation a test stands in for: what replacing the TS driver's environment
    /// does to every check that the evaluation is native.
    #[cfg(test)]
    pub(crate) custom_evaluator: [bool; 2],
    #[cfg(test)]
    pub(crate) twist_calls: Vec<TwistCall>,
    /// Run a full pass before every plant, as the TS tests' eager reference wraps `plantLegs`.
    #[cfg(test)]
    pub(crate) eager_plant: bool,
}

impl Rig {
    // rig.ts Rig.constructor
    pub fn new(profile: Profile, graph: &mut Graph) -> Rig {
        let p = profile;
        graph.update_world_matrix(ROOT, true, true, false);
        let skeleton = SkeletonRefresh::new(graph, ROOT);
        let arm_frame_snapshots = Side::BOTH.map(|side| capture_arm_frame_metrics(&p, graph, side));

        let mut rest = vec![None; graph.len()];
        let mut rest_nodes = Vec::new();
        for &b in p.bones.iter().chain(p.finger_bones.iter().flatten()) {
            if b == NO_NODE {
                continue;
            }
            if rest[b as usize].is_none() {
                rest_nodes.push(b);
            }
            rest[b as usize] = Some(graph.local_quaternion(b));
        }
        let arm_twists = ArmTwists::create(&p, graph);
        let spine = SpineOffsets::new(&p, graph);
        let legs = GroundedLegs::create(&p, graph, &|b| rest_quat(&rest, b));

        let joints = p.anatomy.clone().unwrap_or_else(JointTable::human);
        let girdle = ShoulderGirdle::new();
        let hands = Hands::new(&p, graph);

        // Anatomy has to be built after the finger axes: it reads the same rest
        // geometry to work out which side of the hand the thumb is on.
        let anat = ArmAnatomy::new(&p, graph);
        let fingers = FingerClearance::new(&p, &hands, &anat, |side| finger_clearance(&p, side));
        let elbow = ElbowSearch::new();
        let point = PointSolver::new();

        let humeral_front = Side::BOTH.map(|side| measure_humeral_front(&p, graph, side));
        let chain = ArmChain::new(*hands.palm_local(), humeral_front);

        let mut plant = PlantRecord::default();
        if let Some(hips) = p.bone(BoneSlot::Hips) {
            plant.pre_plant_hips = graph.local_position(hips);
            plant.post_plant_hips = graph.local_position(hips);
            plant.pre_turn_hips_q = graph.local_quaternion(hips);
            plant.post_turn_hips_q = graph.local_quaternion(hips);
        }
        let snapshot = make_body_pose_snapshot(&p);
        let mut rig = Rig {
            p,
            arm_twists,
            rest,
            rest_nodes,
            anat,
            joints,
            spine,
            girdle,
            legs,
            skeleton,
            replayed_root: None,
            hands,
            fingers,
            chain,
            elbow,
            point,
            limits_enabled: true,
            dt: 1.0 / 60.0,
            humeral_front,
            contact_prediction: [None, None],
            arm_solver_off: Vec::with_capacity(2),
            arm_drivers: [None, None],
            arm_frame_snapshots,
            arm_continuation_ready: false,
            arm_contexts: Side::BOTH.map(make_arm_context),
            accepted_hand_pose: [false; 2],
            hand_pose: [HandSensePose::default(); 2],
            accepted_arm_state: [AcceptedArmState::default(); 2],
            body_initialization_state: [AcceptedArmState::default(); 2],
            posed_curls: [[0.0; 5]; 2],
            posed_spread: [[0.0; 5]; 2],
            accepted_body_pose: snapshot,
            proposed_body_pose: snapshot,
            external_arm_revision: 0,
            standing_bootstrap_claimed: false,
            accepted_rise: 0.0,
            accepted_turn: 0.0,
            last_plant_success: true,
            plant,
            actual: [Vec3::default(); 4],
            static_bounded_configuration: ArmConfiguration::default(),
            static_q: [0.0; 7],
            driver_snapshots: [ArmDriverAcceptedSnapshot::default(); 2],
            fore_roll: [0.0; 2],
            upper_roll: [0.0; 2],
            #[cfg(test)]
            passes: RigPasses::default(),
            #[cfg(test)]
            custom_evaluator: [false; 2],
            #[cfg(test)]
            twist_calls: Vec::new(),
            #[cfg(test)]
            eager_plant: false,
        };
        capture_body_pose(
            &rig.p,
            graph,
            &rig.plant,
            &mut rig.accepted_body_pose,
            0.0,
            0.0,
        );
        capture_body_pose(
            &rig.p,
            graph,
            &rig.plant,
            &mut rig.proposed_body_pose,
            0.0,
            0.0,
        );
        for side in Side::BOTH {
            rig.build_driver(graph, side);
        }
        rig.arm_continuation_ready = rig.both_arm_frames_supported(graph);
        rig
    }

    // rig.ts Rig.constructor, one side of its driver loop: a constrained driver, or why not.
    fn build_driver(&mut self, graph: &mut Graph, side: Side) {
        let s = side as usize;
        if self
            .p
            .bone(BoneSlot::arm(ArmSlot::UpperArm, side))
            .is_none()
        {
            return;
        }
        let off = |rig: &mut Rig, reason| rig.arm_solver_off.push(ArmSolverOff { side, reason });
        let (Some(palm_local), Some(humeral_front)) =
            (self.hands.palm_local()[s], self.humeral_front[s])
        else {
            off(self, ArmSolverOffReason::NoPalmFrame);
            return;
        };
        let created = {
            let rest = &self.rest;
            let input = DriverInput {
                profile: &self.p,
                side,
                joints: &self.joints,
                rest: &|b| rest[b as usize],
                finger_axes: &self.hands.fingers,
                palm_local,
                radial_sign: self.anat.radial_sign[s],
                humeral_front,
                finger_clearance: finger_clearance(&self.p, side),
            };
            ArmDriver::create(&input, graph)
        };
        let mut driver = match created {
            Ok(driver) => driver,
            Err(refusal) => {
                off(self, ArmSolverOffReason::Refused(refusal));
                return;
            }
        };
        if !(self.read_arm_forward_context(graph, side, true)
            && self.read_actual_arm_pose(graph, side))
        {
            off(self, ArmSolverOffReason::RestPoseUnreadable);
            return;
        }
        let [u, l, h, n] = self.actual;
        if !driver.seed_from_pose(&self.arm_contexts[s], &u, &l, &h, &n) {
            off(self, ArmSolverOffReason::RestPoseOutsideModel);
            return;
        }
        let mut axis = driver.calibration.hand.axis;
        let mut bind_frame = Mat3::default();
        if hand_frame(&mut axis, &driver.calibration.hand.palm, &mut bind_frame).is_some() {
            self.contact_prediction[s] = Some(ContactPrediction {
                calibration: capture_hand_contact_geometry(
                    &driver.hand_geometry,
                    &driver.calibration.hand.palm,
                ),
                sample: make_hand_geometry_sample(&driver.hand_geometry),
                contact: Vec3::default(),
                bind_frame,
            });
        }
        let roll = driver.accepted_configuration.forearm_roll;
        let forward = driver.accepted_forward;
        self.arm_drivers[s] = Some(driver);
        self.accepted_hand_pose[s] = self.capture_hand_pose(graph, side, true);
        self.fore_roll[s] = roll;
        let (curls, spread) = (
            spec_of(&self.posed_curls[s]),
            spec_of(&self.posed_spread[s]),
        );
        self.capture_accepted_arm_state(graph, side, Some(&forward), &curls, &spread);
    }

    /// One full pass over the root.
    fn full_pass(&mut self, graph: &mut Graph) {
        #[cfg(test)]
        {
            self.passes.full += 1;
        }
        graph.update_matrix_world(ROOT, true);
    }

    fn twists_stage(&mut self, graph: &mut Graph, side: Side) {
        if let Some(twists) = self.arm_twists.as_mut() {
            twists.stage(graph, side);
            #[cfg(test)]
            self.twist_calls.push(TwistCall::Stage(side));
        }
    }

    fn twists_accept(&mut self, graph: &mut Graph, side: Side) {
        if let Some(twists) = self.arm_twists.as_mut() {
            twists.accept(graph, side);
            #[cfg(test)]
            self.twist_calls.push(TwistCall::Accept(side));
        }
    }

    // rig.ts Rig.limitsEnabled (get)
    //
    // Off switch for the anatomical limiting, so a pose can be compared against
    // what the raw geometry produces. Worth keeping: when a gesture looks
    // wrong, the first question is whether the limiter caused it or revealed
    // it, and that is one toggle rather than an afternoon. Only the limiting
    // goes: hand contact is still predicted and the face still clears the hand,
    // so both runs are asked for the same reach.
    pub fn limits_enabled(&self) -> bool {
        self.limits_enabled
    }

    // rig.ts Rig.limitsEnabled (set)
    pub fn set_limits_enabled(&mut self, graph: &mut Graph, on: bool) -> Result<(), LimitsRefusal> {
        if on == self.limits_enabled {
            return Ok(());
        }
        if !on {
            self.limits_enabled = false;
            self.invalidate_arm_continuation();
            return Ok(());
        }

        // Rotations and translation preserve the captured anatomy. A live scale,
        // reflection or shear does not, so keep the legacy path until that metric
        // returns to the one the arm calibration describes.
        if !self.both_arm_frames_supported(graph) {
            self.limits_enabled = true;
            self.invalidate_arm_continuation();
            return Ok(());
        }

        // The diagnostic path can leave a pose outside the hard box or inside the
        // body. Preflight every supported side before exposing constrained mode;
        // a failed re-seed must leave the displayed and accepted poses untouched.
        let (rise, turn) = (self.accepted_rise, self.accepted_turn);
        if !self.reseed_constrained_arms(graph, rise, turn) {
            self.limits_enabled = false;
            self.invalidate_arm_continuation();
            return Err(LimitsRefusal::NoFeasiblePose);
        }
        self.limits_enabled = true;
        self.arm_continuation_ready = true;
        self.chain.release_slew();
        self.external_arm_revision += 1;
        Ok(())
    }

    // rig.ts Rig.fingerAxis and Rig.fingerSplayAxis
    //
    // Curl axis per finger bone and splay axis for proximal finger bones, in that bone's own space.
    pub fn finger_axes(&self) -> &FingerAxes {
        &self.hands.fingers
    }

    // rig.ts Rig.palmLocal
    //
    // Palm normal in hand-bone space.
    pub fn palm_local(&self) -> &[Option<Vec3>; 2] {
        self.hands.palm_local()
    }

    // rig.ts Rig.externalArmRevision
    pub fn external_arm_revision(&self) -> u64 {
        self.external_arm_revision
    }

    // rig.ts Rig.acceptedArmState
    pub fn accepted_arm_state(&self, side: Side) -> &AcceptedArmState {
        &self.accepted_arm_state[side as usize]
    }

    // rig.ts Rig.bootstrapStandingPose
    //
    // Install the default standing pose once, before the first Body frame.
    //
    // This is deliberately a paired static endpoint transaction: no clock or
    // follower has advanced yet, and a partial shoulder/arm pair would make the
    // first displayed pose depend on which side happened to validate first.
    pub fn bootstrap_standing_pose(
        &mut self,
        graph: &mut Graph,
        poses: &[StandingArmPose; 2],
    ) -> bool {
        if self.standing_bootstrap_claimed {
            return false;
        }
        self.standing_bootstrap_claimed = true;
        if !(self.external_arm_revision == 0
            && self.limits_enabled
            && self.both_arm_frames_supported(graph))
        {
            return false;
        }

        let shoulders = Side::BOTH.map(|side| {
            self.p
                .bone(BoneSlot::arm(ArmSlot::Shoulder, side))
                .map(|b| graph.local_quaternion(b))
        });
        let committed = self.bootstrap_pair(graph, poses);
        if !committed {
            for side in Side::BOTH {
                let shoulder = self.p.bone(BoneSlot::arm(ArmSlot::Shoulder, side));
                if let (Some(shoulder), Some(prior)) = (shoulder, shoulders[side as usize]) {
                    graph.set_local_quaternion(shoulder, &prior);
                }
            }
            self.full_pass(graph);
            self.anat.update(graph);
        }
        committed
    }

    // rig.ts Rig.bootstrapStandingPose, the body of its `try`: whether the pair committed.
    fn bootstrap_pair(&mut self, graph: &mut Graph, poses: &[StandingArmPose; 2]) -> bool {
        for side in Side::BOTH {
            let pose = &poses[side as usize];
            let direction_ok = |d: &Vec3| {
                d.x.is_finite() && d.y.is_finite() && d.z.is_finite() && d.length_sq() > 1e-12
            };
            let finite = |spec: &FingerSpec| spec.iter().all(|v| v.is_some_and(f64::is_finite));
            if !([
                pose.shoulder,
                pose.upper_arm,
                pose.lower_arm,
                pose.hand,
                pose.palm,
            ]
            .iter()
            .all(direction_ok)
                && finite(&pose.curls)
                && finite(&pose.spread))
            {
                return false;
            }
            if !self.can_write_arm(side) {
                return false;
            }
        }

        // Both clavicles change the shoulder origins, so stage both before
        // capturing either FK context.
        self.aim_shoulder(graph, Side::L, Some(&poses[0].shoulder));
        self.aim_shoulder(graph, Side::R, Some(&poses[1].shoulder));
        self.full_pass(graph);

        for side in Side::BOTH {
            let s = side as usize;
            let pose = &poses[s];
            let context_ok = self.read_arm_forward_context(graph, side, true);
            let Some(driver) = self.arm_drivers[s].as_mut() else {
                return false;
            };
            if !context_ok {
                return false;
            }
            let context = &self.arm_contexts[s];

            driver.capture_volume_frame(graph, &mut self.anat);
            let palm = driver
                .compose_request(
                    context,
                    &pose.upper_arm,
                    &pose.lower_arm,
                    &pose.hand,
                    Some(&pose.palm),
                    1.0,
                    0.0,
                    &pose.curls,
                    &pose.spread,
                    false,
                )
                .palm;
            let Some(palm) = palm else {
                return false;
            };
            if !driver.configuration_from_pose(
                context,
                &pose.upper_arm,
                &pose.lower_arm,
                &pose.hand,
                Some(&palm),
            ) {
                return false;
            }

            let target_q = driver.target_q;
            if !driver.validate_locked_pose(
                &mut self.anat,
                &target_q,
                context,
                &pose.curls,
                &pose.spread,
                DriverOutput::Output,
            ) {
                let target = driver.target_configuration;
                driver.bound_configuration(&target, &mut self.static_bounded_configuration);
                driver.configuration_to_q(&self.static_bounded_configuration, &mut self.static_q);
                driver.request_for_configuration(
                    &self.static_bounded_configuration,
                    context,
                    &pose.curls,
                    &pose.spread,
                );
                if !driver.restore_endpoint_from(
                    &mut self.anat,
                    &self.static_q,
                    context,
                    0.0,
                    false,
                ) {
                    return false;
                }
            }
        }

        let plans = Side::BOTH.map(|side| {
            let s = side as usize;
            let output = &self.arm_drivers[s]
                .as_ref()
                .expect("both sides were planned")
                .output;
            ArmFrameSideCommit {
                q: output.q,
                forward: output.forward,
                context: self.arm_contexts[s],
                curls: poses[s].curls,
                spread: poses[s].spread,
            }
        });
        let (rise, turn) = (self.accepted_rise, self.accepted_turn);
        if !self.commit_arm_frame(graph, &plans, rise, turn, false) {
            return false;
        }

        for side in Side::BOTH {
            let Some(driver) = self.arm_drivers[side as usize].as_mut() else {
                return false;
            };
            let roll = driver.accepted_configuration.forearm_roll;
            driver.set_request_roll_history(roll);
        }
        let (rise, turn) = (self.accepted_rise, self.accepted_turn);
        capture_body_pose(
            &self.p,
            graph,
            &self.plant,
            &mut self.proposed_body_pose,
            rise,
            turn,
        );
        true
    }

    // rig.ts Rig.armStateForBodyInitialization
    //
    // Read the authoritative accepted pose, or measure the live legacy pose.
    pub fn arm_state_for_body_initialization(
        &mut self,
        graph: &mut Graph,
        side: Side,
    ) -> &AcceptedArmState {
        let s = side as usize;
        if self.limits_enabled
            && self.arm_continuation_ready
            && self.arm_frame_supported(graph, side)
        {
            return &self.accepted_arm_state[s];
        }

        let out = &mut self.body_initialization_state[s];
        out.directions = [[0.0; 3]; 4];
        out.palm = [0.0; 3];
        if self.read_actual_arm_pose(graph, side) {
            let [u, l, h, n] = self.actual;
            let out = &mut self.body_initialization_state[s];
            let (anat, p) = (&mut self.anat, &self.p);
            to_accepted_character(anat, graph, p, &mut out.directions[1], &u, side);
            to_accepted_character(anat, graph, p, &mut out.directions[2], &l, side);
            to_accepted_character(anat, graph, p, &mut out.directions[3], &h, side);
            to_accepted_character(anat, graph, p, &mut out.palm, &n, side);
            if let Some(shoulder) = p.bone(BoneSlot::arm(ArmSlot::Shoulder, side)) {
                let mut d = rest_dir(p, BoneSlot::arm(ArmSlot::Shoulder, side));
                d.apply_quaternion(&graph.world_quaternion(shoulder))
                    .normalize();
                to_accepted_character(anat, graph, p, &mut out.directions[0], &d, side);
            }
        }
        let out = &mut self.body_initialization_state[s];
        out.curls = self.posed_curls[s];
        out.spread = self.posed_spread[s];
        out.forearm_roll = self.fore_roll[s];
        out
    }

    // rig.ts Rig.armDriver
    pub fn arm_driver(&self, side: Side) -> Option<&ArmDriver> {
        self.arm_drivers[side as usize].as_ref()
    }

    /// `armDriver(side)` with the anatomy its solves sample, for the arm transaction's own
    /// calls on the driver.
    pub fn arm_driver_mut(&mut self, side: Side) -> Option<(&mut ArmDriver, &mut ArmAnatomy)> {
        let driver = self.arm_drivers[side as usize].as_mut()?;
        Some((driver, &mut self.anat))
    }

    // rig.ts Rig.predictHandContact
    //
    // Borrowed metric hand-bone geometry; valid until the next prediction for this side.
    //
    // Not gated on the limiter: the calibration is the avatar's shape alone, and
    // withholding it with the limiter off moved that run's blowKiss request 5.8 cm.
    pub fn predict_hand_contact(
        &mut self,
        graph: &mut Graph,
        side: Side,
        selector: &HandContact,
        curls: &FingerSpec,
        spread: &FingerSpec,
    ) -> Option<&ContactPrediction> {
        let s = side as usize;
        if self.contact_prediction[s].is_none() || !self.both_arm_frames_supported(graph) {
            return None;
        }
        let clearance = finger_clearance(&self.p, side);
        let prediction = self.contact_prediction[s].as_mut()?;
        if !sample_hand_contact(
            &prediction.calibration,
            curls,
            spread,
            selector,
            clearance,
            &mut prediction.contact,
        ) {
            return None;
        }
        sample_hand_geometry(
            &prediction.calibration.geometry,
            curls,
            spread,
            &mut prediction.sample,
        );
        for point in &prediction.sample.points {
            let p = &point.position;
            if !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()) {
                return None;
            }
        }
        Some(prediction)
    }

    /// One side's prediction record, present once construction calibrated the hand: the record
    /// `predict_hand_contact` refills in place and lends out.
    pub fn contact_prediction(&self, side: Side) -> Option<&ContactPrediction> {
        self.contact_prediction[side as usize].as_ref()
    }

    // rig.ts Rig.armFrameSupportedFromUpdatedRoot
    fn arm_frame_supported_from_updated_root(&self, graph: &mut Graph, side: Side) -> bool {
        let snapshot = &self.arm_frame_snapshots[side as usize];
        if !(self.arm_drivers[side as usize].is_some() && snapshot.valid && snapshot.len > 0) {
            return false;
        }
        for &(object, captured) in &snapshot.carriers[..snapshot.len] {
            graph.update_parent_world(object);
            let Some(scale) = positive_conformal_scale(&graph.current_parent_world(object)) else {
                return false;
            };
            if (scale - captured).abs() > js_max(scale, captured) * FRAME_TOLERANCE {
                return false;
            }
        }
        true
    }

    // rig.ts Rig.armFrameSupported
    fn arm_frame_supported(&self, graph: &mut Graph, side: Side) -> bool {
        graph.update_world_matrix(ROOT, true, false, false);
        self.arm_frame_supported_from_updated_root(graph, side)
    }

    // rig.ts Rig.constrainedSideSupported
    fn constrained_side_supported(&mut self, graph: &mut Graph, side: Side) -> bool {
        if !self.limits_enabled {
            return false;
        }
        if self.arm_frame_supported(graph, side) {
            return true;
        }
        self.invalidate_arm_continuation();
        false
    }

    // rig.ts Rig.bothArmFramesSupported
    fn both_arm_frames_supported(&self, graph: &mut Graph) -> bool {
        graph.update_world_matrix(ROOT, true, false, false);
        self.arm_frame_supported_from_updated_root(graph, Side::L)
            && self.arm_frame_supported_from_updated_root(graph, Side::R)
    }

    // rig.ts Rig.invalidateArmContinuation
    fn invalidate_arm_continuation(&mut self) {
        if !self.arm_continuation_ready {
            return;
        }
        self.arm_continuation_ready = false;
        self.chain.release_continuity();
    }

    // rig.ts Rig.beginBodyArmFrame
    //
    // Body uses one shared support decision for both arms at the start of a frame.
    pub fn begin_body_arm_frame(&mut self, graph: &mut Graph) -> bool {
        if !(self.limits_enabled && self.both_arm_frames_supported(graph)) {
            self.invalidate_arm_continuation();
            return false;
        }
        self.arm_continuation_ready
    }

    // rig.ts Rig.finishLegacyBodyFrame
    //
    // Re-seed only after a complete legacy frame has been rendered. The TS defaults `turn` to 0.
    pub fn finish_legacy_body_frame(&mut self, graph: &mut Graph, rise: f64, turn: f64) {
        if !(self.limits_enabled && self.both_arm_frames_supported(graph)) {
            self.invalidate_arm_continuation();
        } else if !self.arm_continuation_ready && self.reseed_constrained_arms(graph, rise, turn) {
            self.arm_continuation_ready = true;
            self.external_arm_revision += 1;
        }
        self.twists_accept(graph, Side::L);
        self.twists_accept(graph, Side::R);
    }

    // rig.ts Rig.armForwardContext
    //
    // Refresh and return this side's reusable FK frame.
    pub fn arm_forward_context(
        &mut self,
        graph: &mut Graph,
        side: Side,
    ) -> Option<&ArmForwardContext> {
        self.read_arm_forward_context(graph, side, true)
            .then(|| &self.arm_contexts[side as usize])
    }

    // rig.ts Rig.armForwardContextFromUpdatedBody
    //
    // Read synchronously after applyBodyContext has refreshed the scene.
    // Native evaluation only changes scratch state between the two arm reads.
    // Custom evaluators and a hips frame outside the root retain eager refreshes.
    pub fn arm_forward_context_from_updated_body(
        &mut self,
        graph: &mut Graph,
        side: Side,
    ) -> Option<&ArmForwardContext> {
        if !self.native_arm_evaluation() {
            return self.arm_forward_context(graph, side);
        }
        let mut parent = self.p.bone(BoneSlot::Hips).and_then(|h| graph.parent_of(h));
        while let Some(node) = parent {
            if node == ROOT {
                return self
                    .read_arm_forward_context(graph, side, false)
                    .then(|| &self.arm_contexts[side as usize]);
            }
            parent = graph.parent_of(node);
        }
        self.arm_forward_context(graph, side)
    }

    /// The TS checks that a side's driver still evaluates on its native environment.
    fn native(&self, side: Side) -> bool {
        #[cfg(test)]
        if self.custom_evaluator[side as usize] {
            return false;
        }
        self.arm_drivers[side as usize].is_some()
    }

    // rig.ts Rig.nativeArmEvaluation
    //
    // Both arms evaluate natively, which writes scratch state and never the scene.
    fn native_arm_evaluation(&self) -> bool {
        self.native(Side::L) && self.native(Side::R)
    }

    // rig.ts Rig.skeletonOnly
    //
    // True when the legs were planted this frame and only bones have moved since:
    // that plant refreshed the whole scene, so the skeleton is all a pass need cover.
    // A custom arm evaluator may have moved anything after it, so it keeps full passes.
    fn skeleton_only(&self, after_plant: bool) -> bool {
        after_plant && self.legs.is_some() && self.native_arm_evaluation()
    }

    // rig.ts Rig.refreshScene
    fn refresh_scene(&mut self, graph: &mut Graph, after_plant: bool) {
        if self.skeleton_only(after_plant) {
            #[cfg(test)]
            {
                self.passes.skeleton += 1;
            }
            self.skeleton.run(graph);
        } else {
            self.full_pass(graph);
        }
    }

    /// `root.updateMatrixWorld(true)` for a caller that replays the plain leaves after it:
    /// `SkeletonRefresh::run_once` when `after_plant` holds as for `apply_body_context`, a full
    /// pass otherwise.
    ///
    /// The skeleton pass replays no plain leaf under a subtree it skips, so it also needs the
    /// root where the last full refresh left it: a moved root moves those leaves too.
    pub fn refresh_scene_once(&mut self, graph: &mut Graph, after_plant: bool) {
        let root = world_bits(graph, ROOT);
        if self.skeleton_only(after_plant) && self.replayed_root == Some(root) {
            #[cfg(test)]
            {
                self.passes.skeleton += 1;
            }
            self.skeleton.run_once(graph);
        } else {
            self.full_pass(graph);
            self.replayed_root = Some(world_bits(graph, ROOT));
        }
    }

    // rig.ts Rig.readArmForwardContext: whether `arm_contexts[side]` was refreshed.
    fn read_arm_forward_context(
        &mut self,
        graph: &mut Graph,
        side: Side,
        refresh_scene: bool,
    ) -> bool {
        let s = side as usize;
        let upper = self.p.bone(BoneSlot::arm(ArmSlot::UpperArm, side));
        let parent = upper.and_then(|u| graph.three_parent_of(u));
        let upper_length = self.p.limb[s].upper.unwrap_or(0.0);
        let lower_length = self.p.limb[s].lower.unwrap_or(0.0);
        let (Some(upper), Some(parent)) = (upper, parent) else {
            return false;
        };
        if !(upper_length > 0.0 && lower_length > 0.0 && self.anat.update(graph)) {
            return false;
        }
        if refresh_scene {
            self.full_pass(graph);
        }
        if !arm_context(&self.p, graph, &mut self.anat, side) {
            return false;
        }
        graph.update_world_matrix(upper, true, false, false);
        graph.update_parent_world(parent);
        let context = &mut self.arm_contexts[s];
        context.shoulder = graph.world_position(upper);
        context.upper_length = upper_length;
        context.lower_length = lower_length;
        context.up = *self.anat.up();
        context.right = *self.anat.right();
        context.forward = *self.anat.fwd();
        context.upper_parent_world = graph.parent_world_quaternion(parent);
        true
    }

    // rig.ts Rig.captureProposedBodyContext
    //
    // Capture the once-followed body context that candidate arms will use. The TS defaults
    // `turn` to 0.
    pub fn capture_proposed_body_context(&mut self, graph: &mut Graph, rise: f64, turn: f64) {
        capture_body_pose(
            &self.p,
            graph,
            &self.plant,
            &mut self.proposed_body_pose,
            rise,
            turn,
        );
    }

    // rig.ts Rig.applyBodyContext
    //
    // Rebuild articulation and common airborne transport with separate progress.
    //
    // `after_plant`: the caller planted the legs earlier this frame and has moved only bones
    // since. The TS defaults `transportProgress` to `alpha` and `afterPlant` to false.
    pub fn apply_body_context(
        &mut self,
        graph: &mut Graph,
        alpha: f64,
        transport_progress: f64,
        after_plant: bool,
    ) -> f64 {
        let a = self.accepted_body_pose;
        let b = self.proposed_body_pose;
        let blend = clamp(alpha, 0.0, 1.0);
        for (k, &slot) in BODY_SNAPSHOT_SLOTS.iter().enumerate() {
            let (Some(bone), Some(qa), Some(qb)) = (self.p.bone(slot), a.slots[k], b.slots[k])
            else {
                continue;
            };
            let mut q = qa;
            q.slerp(&qb, blend);
            graph.set_local_quaternion(bone, &q);
        }
        let progress = clamp(transport_progress, 0.0, 1.0);
        let rise = lerp(a.rise, b.rise, progress);
        if let Some(hips) = self.p.bone(BoneSlot::Hips) {
            let mut position = Vec3::default();
            position.lerp_vectors(&a.hips_position, &b.hips_position, blend);
            let up = transport_up(&self.p, graph);
            position.add_scaled_vector(&up, rise);
            graph.set_local_position(hips, &position);
        }
        let turn = lerp(a.turn, b.turn, progress);
        self.plant_legs(graph, rise, turn, after_plant);
        // Grounded legs refresh the whole scene before they read it and every bone
        // they write after that, so only a body without them still needs a pass.
        if self.legs.is_none() {
            self.full_pass(graph);
        }
        self.anat.update(graph);
        rise
    }

    // rig.ts Rig.stageArmForward
    pub fn stage_arm_forward(
        &mut self,
        graph: &mut Graph,
        side: Side,
        forward: &ArmForwardResult,
        curls: &FingerSpec,
        spread: &FingerSpec,
    ) -> bool {
        if !self.can_write_arm(side) {
            return false;
        }
        self.write_arm_forward(graph, side, forward);
        self.curl_hand_bones(graph, side, curls, spread);
        self.copy_posed_finger_spec(side, curls, spread);
        self.full_pass(graph);
        true
    }

    // rig.ts Rig.commitArmFrame
    //
    // Apply and accept both sides only after the common-alpha frame is complete. `after_plant`
    // as for `apply_body_context`; the TS defaults `turn` to 0 and `afterPlant` to false.
    pub fn commit_arm_frame(
        &mut self,
        graph: &mut Graph,
        plans: &[ArmFrameSideCommit; 2],
        rise: f64,
        turn: f64,
        after_plant: bool,
    ) -> bool {
        for side in Side::BOTH {
            if !self.can_write_arm(side) {
                return false;
            }
        }
        // Each side writes only its own chain and reads its parents fresh, so one
        // pass after both covers what either side's fingers left stale.
        for side in Side::BOTH {
            let plan = &plans[side as usize];
            self.write_arm_forward(graph, side, &plan.forward);
            self.curl_hand_bones(graph, side, &plan.curls, &plan.spread);
            self.copy_posed_finger_spec(side, &plan.curls, &plan.spread);
        }
        self.refresh_scene(graph, after_plant);
        for side in Side::BOTH {
            let s = side as usize;
            let plan = &plans[s];
            let Some(driver) = self.arm_drivers[s].as_mut() else {
                return false;
            };
            driver.accept(&plan.q, &plan.context, &plan.curls, &plan.spread);
            let roll = driver.accepted_configuration.forearm_roll;
            let forward = driver.accepted_forward;
            self.fore_roll[s] = roll;
            self.upper_roll[s] = 0.0;
            self.fingers.note_fingers(&self.p, graph, side);
            self.accepted_hand_pose[s] = self.capture_hand_pose(graph, side, false);
            self.capture_accepted_arm_state(graph, side, Some(&forward), &plan.curls, &plan.spread);
        }
        capture_body_pose(
            &self.p,
            graph,
            &self.plant,
            &mut self.accepted_body_pose,
            rise,
            turn,
        );
        self.accepted_rise = rise;
        self.accepted_turn = turn;
        self.twists_accept(graph, Side::L);
        self.twists_accept(graph, Side::R);
        true
    }

    // rig.ts Rig.commitArmTransport
    //
    // Accept only the common signed jump translation after an articulated frame
    // could not be certified. Native torso/head/face self-clearances are invariant
    // under this rigid upper-body translation and yaw. Legs still solve contact;
    // custom environments and carriers outside the hips subtree have no such
    // guarantee. The TS defaults `turn` to 0 and `afterPlant` to false.
    pub fn commit_arm_transport(
        &mut self,
        graph: &mut Graph,
        lift: f64,
        turn: f64,
        after_plant: bool,
    ) -> bool {
        if !(lift.is_finite()
            && turn.is_finite()
            && lift == self.proposed_body_pose.rise
            && turn == self.proposed_body_pose.turn
            && (lift != self.accepted_rise || turn != self.accepted_turn)
            && self.limits_enabled
            && self.arm_continuation_ready
            && self.both_arm_frames_supported(graph))
        {
            return false;
        }
        for side in Side::BOTH {
            if !(self.native(side) && self.can_write_arm(side)) {
                return false;
            }
        }
        if !self.transport_topology_supported(graph) {
            return false;
        }
        for snapshot in [&self.accepted_body_pose, &self.proposed_body_pose] {
            let position = snapshot.hips_position;
            if ![
                position.x,
                position.y,
                position.z,
                snapshot.rise,
                snapshot.turn,
            ]
            .iter()
            .all(|v| v.is_finite())
            {
                return false;
            }
            for (k, &slot) in BODY_SNAPSHOT_SLOTS.iter().enumerate() {
                if self.p.bone(slot).is_none() {
                    continue;
                }
                match snapshot.slots[k] {
                    Some(q) if [q.x, q.y, q.z, q.w].iter().all(|v| v.is_finite()) => {}
                    _ => return false,
                }
            }
        }
        self.apply_body_context(graph, 0.0, 1.0, after_plant);
        let left = self
            .arm_forward_context_from_updated_body(graph, Side::L)
            .is_some();
        let right = self
            .arm_forward_context_from_updated_body(graph, Side::R)
            .is_some();
        if !(left && right && self.last_plant_success) {
            self.apply_body_context(graph, 0.0, 0.0, after_plant);
            return false;
        }
        // Both contexts are ready before accepted history changes on either side.
        // Keep configurations, controls and roll history exactly as last accepted.
        for side in Side::BOTH {
            let s = side as usize;
            let context = self.arm_contexts[s];
            let driver = self.arm_drivers[s].as_mut().expect("checked native above");
            let forward = *driver.refresh_accepted_forward(&context);
            let (curls, spread) = (
                spec_of(&driver.accepted_curls),
                spec_of(&driver.accepted_spread),
            );
            self.write_arm_forward(graph, side, &forward);
            self.curl_hand_bones(graph, side, &curls, &spread);
            self.copy_posed_finger_spec(side, &curls, &spread);
        }
        self.refresh_scene(graph, after_plant);
        for side in Side::BOTH {
            let s = side as usize;
            self.fingers.note_fingers(&self.p, graph, side);
            self.accepted_hand_pose[s] = self.capture_hand_pose(graph, side, false);
            let driver = self.arm_drivers[s].as_ref().expect("checked native above");
            let (forward, curls, spread) = (
                driver.accepted_forward,
                spec_of(&driver.accepted_curls),
                spec_of(&driver.accepted_spread),
            );
            self.capture_accepted_arm_state(graph, side, Some(&forward), &curls, &spread);
        }
        capture_body_pose(
            &self.p,
            graph,
            &self.plant,
            &mut self.accepted_body_pose,
            lift,
            turn,
        );
        self.accepted_rise = lift;
        self.accepted_turn = turn;
        true
    }

    // rig.ts Rig.transportTopologySupported
    //
    // Every self-clearance carrier must share the hips translation, not leg IK.
    fn transport_topology_supported(&self, graph: &Graph) -> bool {
        let p = &self.p;
        let Some(hips) = p.bone(BoneSlot::Hips) else {
            return false;
        };
        let leg_bones = [
            BoneSlot::UpperLegL,
            BoneSlot::LowerLegL,
            BoneSlot::FootL,
            BoneSlot::ToeL,
            BoneSlot::UpperLegR,
            BoneSlot::LowerLegR,
            BoneSlot::FootR,
            BoneSlot::ToeR,
        ]
        .map(|slot| p.bones[slot as usize]);
        let carried = |object: u32| {
            let mut node = Some(object);
            while let Some(n) = node {
                if leg_bones.contains(&n) {
                    return false;
                }
                if n == hips {
                    return true;
                }
                node = graph.parent_of(n);
            }
            false
        };
        for slot in BODY_SNAPSHOT_SLOTS {
            if let Some(bone) = p.bone(slot)
                && !carried(bone)
            {
                return false;
            }
        }
        for side in Side::BOTH {
            for link in ARM_LINKS {
                let bone = p.bone(BoneSlot::arm(link, side));
                // A parent in the ancestor mirror is never carried by the hips.
                let parent = bone.and_then(|b| graph.three_parent_of(b));
                match (bone, parent) {
                    (Some(bone), Some(Parent::Node(parent)))
                        if carried(bone) && carried(parent) => {}
                    _ => return false,
                }
            }
            for finger in Finger::ALL {
                if !p.finger(finger, side).iter().all(|&b| carried(b)) {
                    return false;
                }
            }
        }
        true
    }

    // rig.ts Rig.lastAcceptedHandPose
    pub fn last_accepted_hand_pose(&self, side: Side) -> Option<&HandSensePose> {
        let s = side as usize;
        self.accepted_hand_pose[s].then(|| &self.hand_pose[s])
    }

    // rig.ts Rig.reset
    //
    // Start a frame: every controlled bone back to its rest orientation.
    pub fn reset(&mut self, graph: &mut Graph) {
        for &bone in &self.rest_nodes {
            graph.set_local_quaternion(bone, &rest_quat(&self.rest, bone));
        }
        if let Some(twists) = self.arm_twists.as_ref() {
            twists.reset(graph);
        }
        self.spine.clear();
        self.posed_curls = [[0.0; 5]; 2];
        self.posed_spread = [[0.0; 5]; 2];
    }

    // rig.ts Rig.canWriteArm
    fn can_write_arm(&self, side: Side) -> bool {
        self.arm_drivers[side as usize].is_some()
            && ARM_LINKS
                .iter()
                .all(|&link| self.p.bone(BoneSlot::arm(link, side)).is_some())
    }

    // rig.ts Rig.writeArmForward
    fn write_arm_forward(&mut self, graph: &mut Graph, side: Side, forward: &ArmForwardResult) {
        let [upper, lower, hand] = ARM_LINKS.map(|link| self.p.bone(BoneSlot::arm(link, side)));
        let (Some(upper), Some(lower), Some(hand)) = (upper, lower, hand) else {
            return;
        };
        write_world_rotation(graph, upper, &forward.upper_world);
        write_world_rotation(graph, lower, &forward.lower_world);
        write_world_rotation(graph, hand, &forward.hand_world);
        self.twists_stage(graph, side);
    }

    // rig.ts Rig.readActualArmPose: into `actual`.
    fn read_actual_arm_pose(&mut self, graph: &mut Graph, side: Side) -> bool {
        let [upper, lower, hand] = ARM_LINKS.map(|link| self.p.bone(BoneSlot::arm(link, side)));
        let (Some(upper), Some(lower), Some(hand), Some(palm)) =
            (upper, lower, hand, self.hands.palm_local()[side as usize])
        else {
            return false;
        };
        self.full_pass(graph);
        let p = &self.p;
        let dir = |graph: &mut Graph, bone: u32, link: ArmSlot| {
            let mut v = rest_dir(p, BoneSlot::arm(link, side));
            v.apply_quaternion(&graph.world_quaternion(bone))
                .normalize();
            v
        };
        let u = dir(graph, upper, ArmSlot::UpperArm);
        let l = dir(graph, lower, ArmSlot::LowerArm);
        let h = dir(graph, hand, ArmSlot::Hand);
        let mut n = palm;
        n.apply_quaternion(&graph.world_quaternion(hand))
            .normalize();
        self.actual = [u, l, h, n];
        true
    }

    // rig.ts Rig.captureHandPose: into `hand_pose[side]`, whether it was captured. Without
    // `refresh_scene` the caller refreshed the scene and wrote nothing since.
    fn capture_hand_pose(&mut self, graph: &mut Graph, side: Side, refresh_scene: bool) -> bool {
        let p = &self.p;
        let hand = p.bone(BoneSlot::arm(ArmSlot::Hand, side));
        let elbow = p.bone(BoneSlot::arm(ArmSlot::LowerArm, side));
        let palm_local = self.hands.palm_local()[side as usize];
        let knuckle = p.finger_root(Finger::Middle, side);
        let index = p.finger_root(Finger::Index, side);
        let little = p.finger_root(Finger::Little, side);
        let (Some(hand), Some(elbow), Some(palm_local), Some(knuckle), Some(index), Some(little)) =
            (hand, elbow, palm_local, knuckle, index, little)
        else {
            return false;
        };
        if refresh_scene {
            self.full_pass(graph);
        }
        let out = &mut self.hand_pose[side as usize];
        out.knuckle = graph.world_position(knuckle);
        let q = graph.world_quaternion(hand);
        out.palm = palm_local;
        out.palm.apply_quaternion(&q).normalize();
        out.forearm = graph.world_position(hand);
        let a = graph.world_position(elbow);
        out.forearm.sub(&a).normalize();
        out.index = graph.world_position(index);
        out.little = graph.world_position(little);
        true
    }

    // rig.ts Rig.captureAcceptedArmState
    fn capture_accepted_arm_state(
        &mut self,
        graph: &mut Graph,
        side: Side,
        forward: Option<&ArmForwardResult>,
        curls: &FingerSpec,
        spread: &FingerSpec,
    ) -> bool {
        let s = side as usize;
        let links = match forward {
            Some(f) => [f.u, f.l, f.h, f.palm],
            None => {
                if !self.read_actual_arm_pose(graph, side) {
                    return false;
                }
                self.actual
            }
        };
        let (anat, p) = (&mut self.anat, &self.p);
        let state = &mut self.accepted_arm_state[s];
        to_accepted_character(anat, graph, p, &mut state.directions[1], &links[0], side);
        to_accepted_character(anat, graph, p, &mut state.directions[2], &links[1], side);
        to_accepted_character(anat, graph, p, &mut state.directions[3], &links[2], side);
        to_accepted_character(anat, graph, p, &mut state.palm, &links[3], side);
        if let Some(shoulder) = p.bone(BoneSlot::arm(ArmSlot::Shoulder, side)) {
            let mut d = rest_dir(p, BoneSlot::arm(ArmSlot::Shoulder, side));
            d.apply_quaternion(&graph.world_quaternion(shoulder))
                .normalize();
            to_accepted_character(anat, graph, p, &mut state.directions[0], &d, side);
        }
        for f in 0..5 {
            state.curls[f] = curls[f].unwrap_or(0.0);
            state.spread[f] = spread[f].unwrap_or(0.0);
        }
        state.forearm_roll = self.arm_drivers[s]
            .as_ref()
            .map_or(self.fore_roll[s], |d| d.accepted_configuration.forearm_roll);
        true
    }

    // rig.ts Rig.copyPosedFingerSpec
    fn copy_posed_finger_spec(&mut self, side: Side, curls: &FingerSpec, spread: &FingerSpec) {
        let s = side as usize;
        for f in 0..5 {
            self.posed_curls[s][f] = curls[f].unwrap_or(0.0);
            self.posed_spread[s][f] = spread[f].unwrap_or(0.0);
        }
    }

    /// The TS `this.hands.curlHand(side, curls, spread)`.
    fn curl_hand_bones(
        &self,
        graph: &mut Graph,
        side: Side,
        curls: &FingerSpec,
        spread: &FingerSpec,
    ) {
        let rest = &self.rest;
        self.hands.curl_hand(
            &self.p,
            &self.joints,
            graph,
            &|b| rest_quat(rest, b),
            side,
            curls,
            spread,
        );
    }

    // rig.ts Rig.addOffset
    //
    // Accumulate a small additive rotation on a spine-chain slot (radians).
    pub fn add_offset(&mut self, slot: OffsetSlot, x: f64, y: f64, z: f64) {
        self.spine.add(slot, x, y, z);
    }

    // rig.ts Rig.commitSpine
    //
    // Bake accumulated spine offsets into local quaternions.
    pub fn commit_spine(&self, graph: &mut Graph) {
        let rest = &self.rest;
        self.spine.commit(&self.p, graph, &|b| rest_quat(rest, b));
    }

    // rig.ts Rig.readHeadOffset
    pub fn read_head_offset(&self, graph: &mut Graph, out: &mut Quat) -> bool {
        self.spine.read_head_offset(&self.p, graph, out)
    }

    // rig.ts Rig.commitEyes
    pub fn commit_eyes(&self, graph: &mut Graph) {
        let rest = &self.rest;
        self.spine
            .commit_eyes(&self.p, graph, &|b| rest_quat(rest, b));
    }

    // rig.ts Rig.plantLegs
    //
    // Keep standing feet planted, or carry their contact points through a hop.
    // `turn` (radians about world up) yaws the whole skeleton about the stance
    // centre and carries the legs through the same turn. `after_plant` as for
    // `apply_body_context`; the TS defaults `turn` to 0 and `afterPlant` to false.
    pub fn plant_legs(&mut self, graph: &mut Graph, rise: f64, turn: f64, after_plant: bool) {
        #[cfg(test)]
        if self.eager_plant {
            self.full_pass(graph);
        }
        let hips = self.p.bone(BoneSlot::Hips);
        if let Some(hips) = hips {
            self.plant.pre_plant_hips = graph.local_position(hips);
            self.plant.pre_turn_hips_q = graph.local_quaternion(hips);
        }
        let yaw = if turn.is_finite() { turn } else { 0.0 };
        if let Some(hips) = hips
            && yaw != 0.0
        {
            self.turn_hips(graph, hips, yaw);
        }
        let skeleton_only = self.skeleton_only(after_plant);
        self.last_plant_success = match self.legs.as_mut() {
            Some(legs) => {
                #[cfg(test)]
                {
                    if skeleton_only {
                        self.passes.skeleton += 1;
                    } else {
                        self.passes.full += 1;
                    }
                }
                legs.apply(
                    &self.p,
                    graph,
                    rise,
                    yaw,
                    skeleton_only.then_some(&self.skeleton),
                )
            }
            None => true,
        };
        if let Some(hips) = hips {
            self.plant.post_plant_hips = graph.local_position(hips);
            self.plant.post_turn_hips_q = graph.local_quaternion(hips);
        }
    }

    // rig.ts Rig.turnHips
    //
    // Pivot on the stance centre, not the hips: the pelvis sits a few centimetres
    // ahead of the feet, and a yaw about its own vertical sweeps each foot on that
    // radius and lands it off its mark.
    fn turn_hips(&self, graph: &mut Graph, hips: u32, turn: f64) {
        let Some(parent) = graph.three_parent_of(hips) else {
            return;
        };
        graph.update_parent_world(parent);
        graph.update_matrix(hips);
        let mut world = Mat4::default();
        world.multiply_matrices(
            &graph.current_parent_world(parent),
            &graph.local_matrix(hips),
        );
        let pivot = match self.legs.as_ref() {
            Some(legs) => legs.stance_pivot(graph),
            None => *Vec3::default().set_from_matrix_position(&world),
        };
        // T(p) R_y(turn) T(-p) hipsWorld, carried back through the parent's inverse.
        let mut scratch = Mat4::default();
        world.premultiply(scratch.make_translation(-pivot.x, -pivot.y, -pivot.z));
        world.premultiply(scratch.make_rotation_y(turn));
        world.premultiply(scratch.make_translation(pivot.x, pivot.y, pivot.z));
        world.premultiply(scratch.copy(&graph.current_parent_world(parent)).invert());
        let (mut position, mut quaternion, mut scale) =
            (Vec3::default(), Quat::default(), Vec3::default());
        world.decompose(&mut position, &mut quaternion, &mut scale);
        graph.set_local_position(hips, &position);
        graph.set_local_quaternion(hips, &quaternion);
        graph.update_matrix(hips);
    }

    // rig.ts Rig.girdleRoom
    //
    // See `ShoulderGirdle.girdleRoom`.
    #[allow(clippy::too_many_arguments)]
    pub fn girdle_room(
        &self,
        graph: &mut Graph,
        side: Side,
        target_world: &Vec3,
        dir: &[f64; 3],
        weight: f64,
        turn_out: &mut Vec3,
    ) {
        self.girdle.girdle_room(
            &self.p,
            &self.joints,
            graph,
            side,
            target_world,
            dir,
            weight,
            turn_out,
        );
    }

    // rig.ts Rig.turnGirdle
    //
    // See `ShoulderGirdle.turnGirdle`.
    pub fn turn_girdle(&self, dir: &mut [f64; 3], turn: &Vec3) {
        self.girdle.turn_girdle(dir, turn);
    }

    // rig.ts Rig.aimShoulder
    //
    // Pose the shoulder alone.
    //
    // Split out of `aimArm` because a reach has to be solved from where the upper
    // arm will be, and that is not where it rests: the clavicle carries it a
    // noticeable distance. The caller poses the shoulder, solves, then poses the
    // rest of the chain — `aimArm` re-aims the shoulder to the same direction on
    // its way past, which costs one quaternion and keeps the chain in one place.
    pub fn aim_shoulder(&mut self, graph: &mut Graph, side: Side, dir: Option<&Vec3>) {
        let port = chain_port!(self);
        self.chain.aim_shoulder(&self.p, graph, &port, side, dir);
    }

    // rig.ts Rig.seedDriverFromActual, against `arm_contexts[side]`
    fn seed_driver_from_actual(&mut self, graph: &mut Graph, side: Side) -> bool {
        let s = side as usize;
        if !self.read_actual_arm_pose(graph, side) {
            return false;
        }
        let [u, l, h, n] = self.actual;
        let context = self.arm_contexts[s];
        let (curls, spread) = (
            spec_of(&self.posed_curls[s]),
            spec_of(&self.posed_spread[s]),
        );
        let driver = self.arm_drivers[s]
            .as_mut()
            .expect("a seeded side has a driver");
        if !driver.seed_from_pose(&context, &u, &l, &h, &n) {
            return false;
        }
        let q = driver.accepted_q;
        driver.accept(&q, &context, &curls, &spread);
        true
    }

    // rig.ts Rig.restoreDriverAfterRejectedStatic
    fn restore_driver_after_rejected_static(&mut self, side: Side) {
        let s = side as usize;
        if let Some(driver) = self.arm_drivers[s].as_mut() {
            driver.restore_accepted_state(&self.driver_snapshots[s]);
        }
    }

    // rig.ts Rig.commitStaticArm, committing the driver's `output`. The TS defaults
    // `bumpRevision` to true.
    #[allow(clippy::too_many_arguments)]
    fn commit_static_arm(
        &mut self,
        graph: &mut Graph,
        side: Side,
        context: &ArmForwardContext,
        curls: &FingerSpec,
        spread: &FingerSpec,
        bump_revision: bool,
    ) {
        let s = side as usize;
        let Some(driver) = self.arm_drivers[s].as_ref() else {
            return;
        };
        let (q, forward) = (driver.output.q, driver.output.forward);
        self.write_arm_forward(graph, side, &forward);
        self.curl_hand_bones(graph, side, curls, spread);
        self.copy_posed_finger_spec(side, curls, spread);
        self.full_pass(graph);
        let driver = self.arm_drivers[s].as_mut().expect("checked above");
        driver.accept(&q, context, curls, spread);
        let roll = driver.accepted_configuration.forearm_roll;
        let accepted = driver.accepted_forward;
        self.fore_roll[s] = roll;
        self.upper_roll[s] = 0.0;
        self.fingers.note_fingers(&self.p, graph, side);
        self.accepted_hand_pose[s] = self.capture_hand_pose(graph, side, false);
        self.capture_accepted_arm_state(graph, side, Some(&accepted), curls, spread);
        let (rise, turn) = (self.accepted_rise, self.accepted_turn);
        capture_body_pose(
            &self.p,
            graph,
            &self.plant,
            &mut self.accepted_body_pose,
            rise,
            turn,
        );
        if bump_revision {
            self.external_arm_revision += 1;
        }
        self.twists_accept(graph, side);
    }

    // rig.ts Rig.tryStaticAimArm
    #[allow(clippy::too_many_arguments)]
    fn try_static_aim_arm(
        &mut self,
        graph: &mut Graph,
        side: Side,
        dirs: &[Option<Vec3>; 4],
        twist: f64,
        palm_target: Option<&Vec3>,
        palm_weight: f64,
    ) -> bool {
        let s = side as usize;
        let Some(driver) = self.arm_drivers[s].as_ref() else {
            return false;
        };
        driver.capture_accepted_state(&mut self.driver_snapshots[s]);
        let clavicle = self.p.bone(BoneSlot::arm(ArmSlot::Shoulder, side));
        let prior_clavicle = clavicle.map(|c| graph.local_quaternion(c));
        self.aim_shoulder(graph, side, dirs[0].as_ref());
        if !(self.read_arm_forward_context(graph, side, true)
            && self.seed_driver_from_actual(graph, side))
        {
            if let (Some(clavicle), Some(prior)) = (clavicle, prior_clavicle) {
                graph.set_local_quaternion(clavicle, &prior);
            }
            self.full_pass(graph);
            self.restore_driver_after_rejected_static(side);
            return false;
        }

        let link = |d: Option<Vec3>| {
            let mut v = d.expect("an aimed arm names its upper arm, forearm and hand");
            v.normalize();
            v
        };
        let links = [link(dirs[1]), link(dirs[2]), link(dirs[3])];
        let target_palm = palm_target.map(|t| {
            let mut v = *t;
            v.normalize();
            v
        });
        let context = self.arm_contexts[s];
        let (curls, spread) = (
            spec_of(&self.posed_curls[s]),
            spec_of(&self.posed_spread[s]),
        );
        let driver = self.arm_drivers[s].as_mut().expect("checked above");
        driver.capture_volume_frame(graph, &mut self.anat);
        let prior_roll = driver.request_roll_history();
        driver.compose_request(
            &context,
            &links[0],
            &links[1],
            &links[2],
            target_palm.as_ref(),
            palm_weight,
            twist,
            &curls,
            &spread,
            true,
        );
        if !static_plan(driver, &mut self.anat, &context, &links) {
            driver.set_request_roll_history(prior_roll);
            if let (Some(clavicle), Some(prior)) = (clavicle, prior_clavicle) {
                graph.set_local_quaternion(clavicle, &prior);
            }
            self.full_pass(graph);
            self.restore_driver_after_rejected_static(side);
            return false;
        }
        self.commit_static_arm(graph, side, &context, &curls, &spread, true);
        true
    }

    // rig.ts Rig.tryStaticHand
    fn try_static_hand(
        &mut self,
        graph: &mut Graph,
        side: Side,
        curls: &FingerSpec,
        spread: &FingerSpec,
    ) -> bool {
        let s = side as usize;
        let Some(driver) = self.arm_drivers[s].as_ref() else {
            return false;
        };
        driver.capture_accepted_state(&mut self.driver_snapshots[s]);
        if !(self.read_arm_forward_context(graph, side, true)
            && self.seed_driver_from_actual(graph, side))
        {
            self.restore_driver_after_rejected_static(side);
            return false;
        }
        let context = self.arm_contexts[s];
        let driver = self.arm_drivers[s].as_mut().expect("checked above");
        driver.capture_volume_frame(graph, &mut self.anat);
        let accepted = driver.accepted_configuration;
        driver.request_for_configuration(&accepted, &context, curls, spread);
        let start = driver.accepted_q;
        let status = driver
            .plan_from(&mut self.anat, &start, &context, 0.0, false)
            .status;
        if status == ArmPathStatus::Blocked
            && !driver.restore_endpoint_from(&mut self.anat, &start, &context, 0.0, false)
        {
            self.restore_driver_after_rejected_static(side);
            return false;
        }
        self.commit_static_arm(graph, side, &context, curls, spread, true);
        true
    }

    // rig.ts Rig.noteExternalArmEdit
    fn note_external_arm_edit(&mut self, graph: &mut Graph, side: Side) {
        let s = side as usize;
        self.twists_accept(graph, side);
        let (curls, spread) = (
            spec_of(&self.posed_curls[s]),
            spec_of(&self.posed_spread[s]),
        );
        if !self.capture_accepted_arm_state(graph, side, None, &curls, &spread) {
            return;
        }
        self.accepted_hand_pose[s] = self.capture_hand_pose(graph, side, false);
        let (rise, turn) = (self.accepted_rise, self.accepted_turn);
        capture_body_pose(
            &self.p,
            graph,
            &self.plant,
            &mut self.accepted_body_pose,
            rise,
            turn,
        );
        self.external_arm_revision += 1;
    }

    // rig.ts Rig.reseedConstrainedArms. The TS defaults `rise` and `turn` to the accepted ones.
    fn reseed_constrained_arms(&mut self, graph: &mut Graph, rise: f64, turn: f64) -> bool {
        for side in Side::BOTH {
            let s = side as usize;
            if let Some(driver) = self.arm_drivers[s].as_ref() {
                driver.capture_accepted_state(&mut self.driver_snapshots[s]);
            }
        }

        let mut pending = [false; 2];
        for side in Side::BOTH {
            let s = side as usize;
            let context_ok = self.read_arm_forward_context(graph, side, true);
            if self.arm_drivers[s].is_none() {
                continue;
            }
            if !(context_ok && self.seed_driver_from_actual(graph, side)) {
                self.restore_reseed_snapshots();
                return false;
            }
            let context = self.arm_contexts[s];
            let (curls, spread) = (
                spec_of(&self.posed_curls[s]),
                spec_of(&self.posed_spread[s]),
            );
            let driver = self.arm_drivers[s].as_mut().expect("checked above");
            driver.capture_volume_frame(graph, &mut self.anat);
            let accepted = driver.accepted_configuration;
            driver.bound_configuration(&accepted, &mut self.static_bounded_configuration);
            driver.configuration_to_q(&self.static_bounded_configuration, &mut self.static_q);
            driver.request_for_configuration(
                &self.static_bounded_configuration,
                &context,
                &curls,
                &spread,
            );
            let valid = driver.validate_locked_pose(
                &mut self.anat,
                &self.static_q,
                &context,
                &curls,
                &spread,
                DriverOutput::Output,
            );
            let endpoint_valid = valid
                || driver.restore_endpoint_from(
                    &mut self.anat,
                    &self.static_q,
                    &context,
                    0.0,
                    false,
                );
            if !endpoint_valid {
                self.restore_reseed_snapshots();
                return false;
            }
            pending[s] = true;
        }

        self.accepted_rise = rise;
        self.accepted_turn = turn;
        for side in Side::BOTH {
            let s = side as usize;
            if !pending[s] {
                continue;
            }
            let context = self.arm_contexts[s];
            let (curls, spread) = (
                spec_of(&self.posed_curls[s]),
                spec_of(&self.posed_spread[s]),
            );
            self.commit_static_arm(graph, side, &context, &curls, &spread, false);
            let driver = self.arm_drivers[s]
                .as_mut()
                .expect("a pending side has a driver");
            let roll = driver.accepted_configuration.forearm_roll;
            driver.set_request_roll_history(roll);
        }
        true
    }

    // rig.ts Rig.restoreReseedSnapshots
    fn restore_reseed_snapshots(&mut self) {
        for side in Side::BOTH {
            self.restore_driver_after_rejected_static(side);
        }
    }

    // rig.ts Rig.aimArm
    //
    // Pose one arm. `dirs` holds world-space unit directions in `ArmSlot` order;
    // omitted slots keep their rest orientation relative to the parent. A constrained aim
    // needs the upper arm, forearm and hand, as the TS reads them unchecked.
    //
    // Returns false when a constrained side rejected the request: the arm, its
    // clavicle and the accepted history stay exactly as they were. Falling back
    // to the unconstrained writer there would publish a pose no limit certified.
    // The TS defaults `twist` to 0, `palmTarget` to null and `palmWeight` to 1.
    #[allow(clippy::too_many_arguments)]
    pub fn aim_arm(
        &mut self,
        graph: &mut Graph,
        side: Side,
        dirs: &[Option<Vec3>; 4],
        twist: f64,
        palm_target: Option<&Vec3>,
        palm_weight: f64,
    ) -> bool {
        if self.constrained_side_supported(graph, side) {
            return self.try_static_aim_arm(graph, side, dirs, twist, palm_target, palm_weight);
        }
        self.aim_arm_legacy(graph, side, dirs, twist, palm_target, palm_weight);
        self.note_external_arm_edit(graph, side);
        true
    }

    // rig.ts Rig.aimArmLegacy
    //
    // Legacy single-chain path, used only when limiting is explicitly disabled or unsupported.
    #[allow(clippy::too_many_arguments)]
    pub fn aim_arm_legacy(
        &mut self,
        graph: &mut Graph,
        side: Side,
        dirs: &[Option<Vec3>; 4],
        twist: f64,
        palm_target: Option<&Vec3>,
        palm_weight: f64,
    ) {
        let mut port = chain_port!(self);
        self.chain.aim_arm_legacy(
            &self.p,
            &self.joints,
            graph,
            &mut self.anat,
            &mut port,
            side,
            dirs,
            twist,
            palm_target,
            palm_weight,
        );
    }

    // rig.ts Rig.measure
    //
    // Measure one arm as it currently stands, for the panel.
    //
    // Reads the posed bones rather than the requested directions on purpose: what
    // is worth showing is the pose that survived the clamp, not the one that was
    // asked for. The labels are the TS side's; this returns the readings' numbers.
    pub fn measure(&mut self, graph: &mut Graph, side: Side) -> Option<[Reading; 9]> {
        let p = &self.p;
        let [u, l, h] = ARM_LINKS.map(|link| p.bone(BoneSlot::arm(link, side)));
        let (Some(u), Some(l), Some(h)) = (u, l, h) else {
            return None;
        };
        if !self.anat.update(graph) {
            return None;
        }
        arm_context(p, graph, &mut self.anat, side);
        let palm = match self.hands.palm_local()[side as usize] {
            Some(local) => {
                let mut v = local;
                v.apply_quaternion(&graph.world_quaternion(h)).normalize();
                v
            }
            None => {
                let mut v = *self.anat.up();
                v.negate();
                v
            }
        };
        let dir = |graph: &mut Graph, bone: u32, link: ArmSlot| {
            let mut v = rest_dir(p, BoneSlot::arm(link, side));
            v.apply_quaternion(&graph.world_quaternion(bone))
                .normalize();
            v
        };
        let du = dir(graph, u, ArmSlot::UpperArm);
        let dl = dir(graph, l, ArmSlot::LowerArm);
        let dh = dir(graph, h, ArmSlot::Hand);
        self.anat.measure(
            side,
            &du,
            &dl,
            &dh,
            Some(&palm),
            self.fore_roll[side as usize],
            self.upper_roll[side as usize],
        );
        Some(self.anat.report())
    }

    // rig.ts Rig.solveReachNatural
    //
    // Reach a wrist to a world position, choosing the elbow rather than being
    // told it.
    //
    // The authored alternative is `solveReach` with an explicit angle, and it is
    // the wrong default: the angle is measured from the body's forward direction
    // about a line whose bearing changes with every target, so one constant means
    // a different elbow for every gesture that uses it. Every face-touching pose
    // in the table carried the same -0.3, which put the elbow in front of the
    // chest for a hand going to the crown and folded the arm across the face.
    //
    // `pole` is a world point the elbow is drawn toward, as the gesture table
    // states one; without it the search predicts its own. See `ElbowSearch`.
    // Returns whether `out` was solved (the TS returns `out` or null).
    pub fn solve_reach_natural(
        &mut self,
        graph: &mut Graph,
        side: Side,
        target_world: &Vec3,
        hand_dir: Option<&Vec3>,
        out: &mut ArmSolution,
        pole: Option<&Vec3>,
    ) -> bool {
        let mut ctx = RigElbowPort {
            p: &self.p,
            joints: &self.joints,
            dt: self.dt,
        };
        self.elbow
            .search(
                &self.p,
                graph,
                &mut self.anat,
                &mut ctx,
                side,
                target_world,
                hand_dir,
                None,
                out,
                pole,
            )
            .is_some()
    }

    // rig.ts Rig.solvePoint
    //
    // Back-solve an arm from a fingertip. See `point`, which holds the
    // arithmetic that turns a bearing into a wrist target.
    pub fn solve_point(
        &mut self,
        graph: &mut Graph,
        side: Side,
        spec: &PointRequest,
        out: &mut ArmSolution,
    ) -> bool {
        let elbow = self.elbow;
        let mut ctx = RigElbowPort {
            p: &self.p,
            joints: &self.joints,
            dt: self.dt,
        };
        let profile = &self.p;
        let mut search = |graph: &mut Graph,
                          anat: &mut ArmAnatomy,
                          side: Side,
                          wrist: &Vec3,
                          hand_dir: Option<&Vec3>,
                          palm_n: Option<&Vec3>,
                          out: &mut ArmSolution| {
            elbow.search(
                profile, graph, anat, &mut ctx, side, wrist, hand_dir, palm_n, out, None,
            )
        };
        self.point.solve(
            profile,
            &self.joints,
            graph,
            &mut self.anat,
            &mut search,
            side,
            spec,
            out,
        )
    }

    // rig.ts Rig.solveReach
    //
    // Solve a two-link reach so the wrist lands on `targetWorld`. See
    // `reach`, which holds the geometry, and `reachRef` for `framed`.
    pub fn solve_reach(
        &mut self,
        graph: &mut Graph,
        side: Side,
        target_world: &Vec3,
        elbow_angle: f64,
        out: &mut ReachLinks,
        framed: Option<bool>,
    ) -> bool {
        solve_reach(
            &self.p,
            &self.joints,
            graph,
            &mut self.anat,
            side,
            target_world,
            elbow_angle,
            out,
            framed,
        )
    }

    // rig.ts Rig.curlFinger
    //
    // Curl a finger. See `Hands.curlFinger`.
    //
    // Returns false when a constrained side rejected the shape, as `aim_arm`.
    pub fn curl_finger(
        &mut self,
        graph: &mut Graph,
        name: Finger,
        side: Side,
        amount: f64,
    ) -> bool {
        let s = side as usize;
        if self.constrained_side_supported(graph, side) {
            let mut curls = spec_of(&self.posed_curls[s]);
            curls[name as usize] = Some(amount);
            let spread = spec_of(&self.posed_spread[s]);
            return self.try_static_hand(graph, side, &curls, &spread);
        }
        self.curl_finger_legacy(graph, name, side, amount);
        self.posed_curls[s][name as usize] = amount;
        self.note_external_arm_edit(graph, side);
        true
    }

    // rig.ts Rig.curlHand
    //
    // Returns false when a constrained side rejected the shape, as `aim_arm`. The TS defaults
    // `spread` to `{}`.
    pub fn curl_hand(
        &mut self,
        graph: &mut Graph,
        side: Side,
        spec: &FingerSpec,
        spread: &FingerSpec,
    ) -> bool {
        if self.constrained_side_supported(graph, side) {
            return self.try_static_hand(graph, side, spec, spread);
        }
        self.curl_hand_legacy(graph, side, spec, spread);
        self.note_external_arm_edit(graph, side);
        true
    }

    // rig.ts Rig.curlFingerLegacy
    //
    // Legacy direct finger write, used by Body only for an explicit limiter opt-out.
    pub fn curl_finger_legacy(&mut self, graph: &mut Graph, name: Finger, side: Side, amount: f64) {
        // Keep the splay the record holds, as the constrained path does.
        let rest = &self.rest;
        self.hands.curl_finger(
            &self.p,
            &self.joints,
            graph,
            &|b| rest_quat(rest, b),
            name,
            side,
            amount,
            self.posed_spread[side as usize][name as usize],
        );
    }

    // rig.ts Rig.curlHandLegacy
    //
    // Legacy direct hand write, used by Body only for an explicit limiter opt-out. The TS
    // defaults `spread` to `{}`.
    pub fn curl_hand_legacy(
        &mut self,
        graph: &mut Graph,
        side: Side,
        spec: &FingerSpec,
        spread: &FingerSpec,
    ) {
        self.curl_hand_bones(graph, side, spec, spread);
        // Before clearance bends any: record the uncropped shape in the frame the
        // reached hand actually carries wherever it is placed next.
        self.fingers.note_fingers(&self.p, graph, side);
        let rest = &self.rest;
        let rig = FingerRig {
            p: &self.p,
            joints: &self.joints,
            hands: &self.hands,
            rest_of: &|b| rest_quat(rest, b),
        };
        let posed =
            self.fingers
                .curl_clear_of_face(&rig, graph, &mut self.anat, side, spec, spread);
        // `clearFingers` can bend the fingers farther or straighten them to keep
        // their tips off the face. Preserve the final rendered controls for the
        // next constrained re-seed, rather than the values before clearance.
        self.copy_posed_finger_spec(side, &posed, spread);
        self.twists_stage(graph, side);
    }

    // rig.ts Rig.fingerClearance
    //
    // How far off the skin a finger's bones are held: half its thickness, from the knuckle pitch.
    pub fn finger_clearance(&self, side: Side) -> f64 {
        finger_clearance(&self.p, side)
    }

    // rig.ts Rig.fingerShape
    //
    // The hand's finger joints and tips as last posed, in the frame of the
    // pointing direction and palm it actually reached (see `handFrame`): where
    // a hand puts its fingers, for placing it somewhere it has not been yet. A
    // roll budget and wrist limits can leave the hand short of the request;
    // measuring the bones in that requested frame makes the recorded shape
    // depend on how much the pose was clamped. `clearFace` feeds that shape into
    // the next frame's wrist target, so the mismatch feeds back into the arm and
    // made face poses depend on the update rate.
    pub fn finger_shape(&self, side: Side) -> &[Vec3] {
        self.fingers.finger_shape(side)
    }

    // rig.ts Rig.fingerFrame
    //
    // The world frame, as `handFrame` builds it, that the hand reached when
    // `fingerShape` was recorded: the two together are the hand as last posed.
    pub fn finger_frame(&self, side: Side) -> &Mat3 {
        self.fingers.finger_frame(side)
    }
}

/// What the rig's tests share: node access, the base avatar in the shapes the TS tests build,
/// and the arm wiring `Rig` gives the reach, elbow and point solvers.
#[cfg(test)]
pub(crate) mod testkit;

/// `tests/corpora/rig-a-battery`: the TS rig leaf modules on the base avatar through a fixed run
/// of their calls, replayed step by step on the port. The recording is a fixed golden.
#[cfg(test)]
mod battery;

#[cfg(test)]
pub(crate) mod tests;
