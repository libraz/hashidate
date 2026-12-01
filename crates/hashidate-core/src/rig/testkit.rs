use super::arm_chain::{ArmChain, ArmChainPort};
use super::arm_configuration::{
    ArmCalibration, ArmConfiguration, ArmForwardContext, ArmForwardResult,
};
use super::arm_driver::{ArmDriver, DriverInput};
use super::arm_twists::ArmTwists;
use super::elbow::{ElbowContext, ElbowSearch};
use super::hand_geometry::HandGeometryCalibration;
use super::hands::FingerSpec;
use super::hands::Hands;
use super::point::{PointRequest, PointSolver};
use super::reach::{ArmSolution, ReachLinks, length, solve_reach};
use crate::anatomy::arm::ArmAnatomy;
use crate::anatomy::joints::{FINGER_WIDTH, HAND_CONTACT, JointTable};
use crate::anatomy::testkit as anatomy;
use crate::math::{Mat4, Quat, Vec3};
use crate::profile::{ArmSlot, BoneSlot, Finger, Profile, Side, base};
use crate::scene::graph::{Graph, NO_NODE, RECORD, Shape, flag};

/// `new Quaternion().setFromEuler(new Euler(x, y, z))`.
pub fn euler(x: f64, y: f64, z: f64) -> Quat {
    *Quat::default().set_from_euler_xyz(x, y, z)
}

pub fn bone(p: &Profile, slot: BoneSlot) -> u32 {
    p.bone(slot)
        .unwrap_or_else(|| panic!("the base avatar has no {slot:?}"))
}

/// Every node's local quaternion as it stands, for a `restOf`.
pub fn rest_table(g: &Graph) -> Vec<f64> {
    g.quaternion.clone()
}

/// `restOf` over a table from [`rest_table`].
pub fn rest_of(table: &[f64]) -> impl Fn(u32) -> Quat + '_ {
    move |i| {
        let n = 4 * i as usize;
        Quat::new(table[n], table[n + 1], table[n + 2], table[n + 3])
    }
}

/// The base avatar with its world matrices current.
pub fn avatar() -> (Graph, Profile) {
    anatomy::graph_and_profile(0.0, 1.0)
}

/// `armatureScale: 0.01`: the root scaled by a hundredth and every other node's offset
/// stated a hundred times larger, so the world is unchanged and local units are centimetres.
pub fn centimetre(g: &mut Graph) {
    for s in &mut g.scale[0..3] {
        *s *= 0.01;
    }
    for p in &mut g.position[3..] {
        *p /= 0.01;
    }
    g.update_matrix_world(0, true);
}

/// The base avatar with a plain node inserted between the root and the hips, the frame the
/// legs then measure in. Returns the frame's node.
pub fn with_frame_above_hips() -> (Graph, Profile, u32) {
    let (src, mut p) = base::avatar();
    let h = bone(&p, BoneSlot::Hips);
    let remap = |i: u32| if i == NO_NODE || i < h { i } else { i + 1 };
    let n = src.len();
    let mut g = Graph::new(Shape {
        nodes: n + 1,
        meshes: src.mesh_nodes.len(),
        skeletons: src.skeleton_offsets.len() - 1,
        bones: src.bone_nodes.len(),
    });
    let identity = Mat4::default();
    for i in 0..n {
        if i == h as usize {
            let mut r = [0.0; RECORD];
            r[3..7].copy_from_slice(&[0.0, 0.0, 0.0, 1.0]);
            r[7..10].copy_from_slice(&[1.0; 3]);
            r[13..29].copy_from_slice(&identity.elements);
            r[29..45].copy_from_slice(&identity.elements);
            g.push_node(
                src.parent[i],
                flag::MATRIX_AUTO_UPDATE | flag::MATRIX_WORLD_AUTO_UPDATE,
                &r,
            );
        }
        let mut r = [0.0; RECORD];
        r[0..3].copy_from_slice(&src.position[3 * i..3 * i + 3]);
        r[3..7].copy_from_slice(&src.quaternion[4 * i..4 * i + 4]);
        r[7..10].copy_from_slice(&src.scale[3 * i..3 * i + 3]);
        r[10..13].copy_from_slice(&src.pivot[3 * i..3 * i + 3]);
        r[13..29].copy_from_slice(&src.matrix[16 * i..16 * i + 16]);
        r[29..45].copy_from_slice(&src.matrix_world[16 * i..16 * i + 16]);
        let parent = if i == h as usize {
            h
        } else {
            remap(src.parent[i])
        };
        g.push_node(parent, src.flags[i], &r);
    }
    let mat = |s: &[f64], k: usize| {
        let mut e = [0.0; 16];
        e.copy_from_slice(&s[16 * k..16 * k + 16]);
        Mat4::from_elements(e)
    };
    for (m, &node) in src.mesh_nodes.iter().enumerate() {
        g.push_mesh(
            remap(node),
            &mat(&src.bind_matrix, m),
            &mat(&src.bind_matrix_inverse, m),
        );
    }
    for s in 0..src.skeleton_offsets.len() - 1 {
        g.push_skeleton();
        for b in src.skeleton_offsets[s] as usize..src.skeleton_offsets[s + 1] as usize {
            g.push_bone(remap(src.bone_nodes[b]), &mat(&src.bone_inverses, b));
        }
    }
    g.build();
    for b in &mut p.bones {
        *b = remap(*b);
    }
    for chain in &mut p.finger_bones {
        for b in chain {
            *b = remap(*b);
        }
    }
    for t in p.arm_twists.iter_mut().flatten() {
        t.primary = remap(t.primary);
        t.next = remap(t.next);
        t.helper = remap(t.helper);
    }
    g.update_matrix_world(0, true);
    (g, p, h)
}

/// `parent.add(helper); helper.add(child)` before the profile is built: a plain node with
/// the given transform inserted above `child`, which keeps its own. The table stays in
/// traverse order with the helper just before `child`; the profile is renumbered to match.
/// Returns the helper's node.
pub fn with_helper_above(
    src: &Graph,
    p: &Profile,
    child: u32,
    position: &Vec3,
    quaternion: &Quat,
    scale: &Vec3,
) -> (Graph, Profile, u32) {
    let mut p = p.clone();
    let remap = |i: u32| {
        if i == NO_NODE || i < child { i } else { i + 1 }
    };
    let n = src.len();
    let mut g = Graph::new(Shape {
        nodes: n + 1,
        meshes: src.mesh_nodes.len(),
        skeletons: src.skeleton_offsets.len() - 1,
        bones: src.bone_nodes.len(),
    });
    let identity = Mat4::default();
    for i in 0..n {
        if i == child as usize {
            let mut r = [0.0; RECORD];
            r[0..3].copy_from_slice(&[position.x, position.y, position.z]);
            r[3..7].copy_from_slice(&[quaternion.x, quaternion.y, quaternion.z, quaternion.w]);
            r[7..10].copy_from_slice(&[scale.x, scale.y, scale.z]);
            r[13..29].copy_from_slice(&identity.elements);
            r[29..45].copy_from_slice(&identity.elements);
            g.push_node(
                src.parent[i],
                flag::MATRIX_AUTO_UPDATE | flag::MATRIX_WORLD_AUTO_UPDATE,
                &r,
            );
        }
        let mut r = [0.0; RECORD];
        r[0..3].copy_from_slice(&src.position[3 * i..3 * i + 3]);
        r[3..7].copy_from_slice(&src.quaternion[4 * i..4 * i + 4]);
        r[7..10].copy_from_slice(&src.scale[3 * i..3 * i + 3]);
        r[10..13].copy_from_slice(&src.pivot[3 * i..3 * i + 3]);
        r[13..29].copy_from_slice(&src.matrix[16 * i..16 * i + 16]);
        r[29..45].copy_from_slice(&src.matrix_world[16 * i..16 * i + 16]);
        let parent = if i == child as usize {
            child
        } else {
            remap(src.parent[i])
        };
        g.push_node(parent, src.flags[i], &r);
    }
    let mat = |s: &[f64], k: usize| {
        let mut e = [0.0; 16];
        e.copy_from_slice(&s[16 * k..16 * k + 16]);
        Mat4::from_elements(e)
    };
    for (m, &node) in src.mesh_nodes.iter().enumerate() {
        g.push_mesh(
            remap(node),
            &mat(&src.bind_matrix, m),
            &mat(&src.bind_matrix_inverse, m),
        );
    }
    for s in 0..src.skeleton_offsets.len() - 1 {
        g.push_skeleton();
        for b in src.skeleton_offsets[s] as usize..src.skeleton_offsets[s + 1] as usize {
            g.push_bone(remap(src.bone_nodes[b]), &mat(&src.bone_inverses, b));
        }
    }
    g.build();
    for b in &mut p.bones {
        *b = remap(*b);
    }
    for chain in &mut p.finger_bones {
        for b in chain {
            *b = remap(*b);
        }
    }
    for t in p.arm_twists.iter_mut().flatten() {
        t.primary = remap(t.primary);
        t.next = remap(t.next);
        t.helper = remap(t.helper);
    }
    g.update_matrix_world(0, true);
    (g, p, child)
}

/// 64-bit FNV-1a over every node's position, quaternion, scale, matrix, matrixWorld and
/// matrixWorldNeedsUpdate, in node order: f64 little-endian with NaN as one pattern, the
/// flag as a byte, as the recorded batteries hash the TypeScript tree.
pub fn graph_hash(g: &Graph) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut byte = |b: u8| {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    let f64s = |values: &[f64], byte: &mut dyn FnMut(u8)| {
        for &v in values {
            let bits = if v.is_nan() {
                0x7ff8_0000_0000_0000
            } else {
                v.to_bits()
            };
            for b in bits.to_le_bytes() {
                byte(b);
            }
        }
    };
    for i in 0..g.len() {
        f64s(&g.position[3 * i..3 * i + 3], &mut byte);
        f64s(&g.quaternion[4 * i..4 * i + 4], &mut byte);
        f64s(&g.scale[3 * i..3 * i + 3], &mut byte);
        f64s(&g.matrix[16 * i..16 * i + 16], &mut byte);
        f64s(&g.matrix_world[16 * i..16 * i + 16], &mut byte);
        byte(u8::from(g.flags[i] & flag::MATRIX_WORLD_NEEDS_UPDATE != 0));
    }
    h
}

/// 64-bit FNV-1a over f64s, little-endian with NaN as one pattern: `makeFnv64().f64s(values)`.
pub fn fnv_f64s(values: &[f64]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &v in values {
        let bits = if v.is_nan() {
            0x7ff8_0000_0000_0000
        } else {
            v.to_bits()
        };
        for b in bits.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// `Rig.armContext`: hand the anatomy model this arm's origin and segment lengths.
pub fn arm_context(p: &Profile, graph: &mut Graph, anat: &mut ArmAnatomy, side: Side) -> bool {
    let upper = p.bone(BoneSlot::arm(ArmSlot::UpperArm, side));
    let limb = &p.limb[side as usize];
    let (Some(upper), Some(la)) = (upper, length(limb.upper)) else {
        anat.clear_arm();
        return false;
    };
    graph.update_world_matrix(upper, true, false, false);
    let s = graph.world_position(upper);
    anat.set_arm(
        &s,
        la,
        limb.lower.unwrap_or(0.0),
        limb.tip[Finger::Middle as usize].unwrap_or(0.0) * HAND_CONTACT,
    );
    true
}

/// The elbow search's view of the rig, as `Rig` wires it.
pub struct Context<'a> {
    pub p: &'a Profile,
    pub joints: &'a JointTable,
    pub dt: f64,
}

impl ElbowContext for Context<'_> {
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

/// The arm solvers of a `Rig` on the base avatar, with its frame refreshed.
pub struct Arms {
    pub graph: Graph,
    pub profile: Profile,
    pub anat: ArmAnatomy,
    pub joints: JointTable,
    pub elbow: ElbowSearch,
    pub point: PointSolver,
    pub dt: f64,
}

impl Arms {
    pub fn new() -> Arms {
        let (graph, profile) = avatar();
        Arms::of(graph, profile)
    }

    pub fn of(mut graph: Graph, profile: Profile) -> Arms {
        let anat = ArmAnatomy::new(&profile, &mut graph);
        let joints = profile.anatomy.clone().unwrap_or_else(JointTable::human);
        let mut arms = Arms {
            graph,
            profile,
            anat,
            joints,
            elbow: ElbowSearch::new(),
            point: PointSolver::new(),
            dt: 1.0 / 60.0,
        };
        assert!(arms.anat.update(&mut arms.graph));
        arms
    }

    pub fn shoulder(&mut self, side: Side) -> Vec3 {
        let upper = bone(&self.profile, BoneSlot::arm(ArmSlot::UpperArm, side));
        self.graph.update_world_matrix(upper, true, false, false);
        self.graph.world_position(upper)
    }

    /// `Rig.solveReach`, with `framed` left to the solver.
    pub fn solve_reach(
        &mut self,
        side: Side,
        target: &Vec3,
        angle: f64,
        out: &mut ReachLinks,
    ) -> bool {
        solve_reach(
            &self.profile,
            &self.joints,
            &mut self.graph,
            &mut self.anat,
            side,
            target,
            angle,
            out,
            None,
        )
    }

    /// `Rig.solveReachNatural`.
    pub fn solve_reach_natural(
        &mut self,
        side: Side,
        target: &Vec3,
        hand_dir: Option<&Vec3>,
        out: &mut ArmSolution,
        pole: Option<&Vec3>,
    ) -> bool {
        let mut ctx = Context {
            p: &self.profile,
            joints: &self.joints,
            dt: self.dt,
        };
        self.elbow
            .search(
                &self.profile,
                &mut self.graph,
                &mut self.anat,
                &mut ctx,
                side,
                target,
                hand_dir,
                None,
                out,
                pole,
            )
            .is_some()
    }

    /// `Rig.solvePoint`.
    pub fn solve_point(&mut self, side: Side, spec: &PointRequest, out: &mut ArmSolution) -> bool {
        let elbow = self.elbow;
        let mut ctx = Context {
            p: &self.profile,
            joints: &self.joints,
            dt: self.dt,
        };
        let profile = &self.profile;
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
            &mut self.graph,
            &mut self.anat,
            &mut search,
            side,
            spec,
            out,
        )
    }
}

/// vitest's `toBeCloseTo(b, digits)`.
pub fn close(a: f64, b: f64, digits: i32) {
    anatomy::close(a, b, digits);
}

/// `Rig`'s rest map, per node: every profile bone and finger bone as it stands, `None`
/// elsewhere.
pub fn rig_rest(g: &Graph, p: &Profile) -> Vec<Option<Quat>> {
    let mut table = vec![None; g.len()];
    for &b in p.bones.iter().chain(p.finger_bones.iter().flatten()) {
        if b != NO_NODE {
            table[b as usize] = Some(g.local_quaternion(b));
        }
    }
    table
}

/// `Rig.fingerClearance`.
pub fn finger_clearance(p: &Profile, side: Side) -> f64 {
    0.5 * FINGER_WIDTH * p.limb[side as usize].pitch.unwrap_or(0.0)
}

/// The humeral front the `Rig` constructor derives from the body frame, in upper-arm space.
pub fn humeral_front(p: &Profile, g: &mut Graph, side: Side) -> Option<Vec3> {
    let upper = p.bone(BoneSlot::arm(ArmSlot::UpperArm, side))?;
    let chest = p.chest()?;
    let body = p.body?;
    g.update_world_matrix(upper, true, false, false);
    let mut q = g.world_quaternion(upper);
    let mut along = p.rest_dir[BoneSlot::arm(ArmSlot::UpperArm, side) as usize]?;
    along.apply_quaternion(&q);
    let mut front = body.forward;
    front.apply_quaternion(&g.world_quaternion(chest));
    let d = -front.dot(&along);
    front.add_scaled_vector(&along, d);
    if front.length_sq() <= 1e-8 {
        return None;
    }
    q.invert();
    Some(*front.normalize().apply_quaternion(&q))
}

/// `Rig.readArmForwardContext(side, true)`.
pub fn forward_context(
    p: &Profile,
    g: &mut Graph,
    anat: &mut ArmAnatomy,
    side: Side,
) -> Option<ArmForwardContext> {
    let upper = p.bone(BoneSlot::arm(ArmSlot::UpperArm, side))?;
    let parent = g.parent_of(upper)?;
    let limb = &p.limb[side as usize];
    let upper_length = limb.upper.unwrap_or(0.0);
    let lower_length = limb.lower.unwrap_or(0.0);
    if !(upper_length > 0.0 && lower_length > 0.0 && anat.update(g)) {
        return None;
    }
    g.update_matrix_world(0, true);
    if !arm_context(p, g, anat, side) {
        return None;
    }
    g.update_world_matrix(upper, true, false, false);
    g.update_world_matrix(parent, true, false, false);
    let shoulder = g.world_position(upper);
    Some(ArmForwardContext {
        side,
        shoulder,
        upper_length,
        lower_length,
        up: *anat.up(),
        right: *anat.right(),
        forward: *anat.fwd(),
        upper_parent_world: g.world_quaternion(parent),
    })
}

/// `Rig.readActualArmPose`: the posed upper arm, forearm, hand and palm directions.
pub fn actual_arm_pose(p: &Profile, g: &mut Graph, palm: &Vec3, side: Side) -> [Vec3; 4] {
    g.update_matrix_world(0, true);
    let dir = |g: &mut Graph, slot: ArmSlot| {
        let b = bone(p, BoneSlot::arm(slot, side));
        let mut v = p.rest_dir[BoneSlot::arm(slot, side) as usize].unwrap();
        v.apply_quaternion(&g.world_quaternion(b)).normalize();
        v
    };
    let u = dir(g, ArmSlot::UpperArm);
    let l = dir(g, ArmSlot::LowerArm);
    let h = dir(g, ArmSlot::Hand);
    let mut n = *palm;
    n.apply_quaternion(&g.world_quaternion(bone(p, BoneSlot::arm(ArmSlot::Hand, side))))
        .normalize();
    [u, l, h, n]
}

/// One changed expected value at a call's output field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedChange {
    pub corpus: String,
    pub stream_offset: usize,
    pub record: String,
    pub field: String,
    pub before: Vec<u64>,
    pub after: Vec<u64>,
}

impl ExpectedChange {
    pub fn json_line(&self) -> String {
        let bits = |values: &[u64]| {
            let items: Vec<String> = values.iter().map(|v| format!("\"{v:016x}\"")).collect();
            format!("[{}]", items.join(","))
        };
        format!(
            "{{\"type\":\"change\",\"corpus\":\"{}\",\"streamOffset\":{},\"record\":\"{}\",\"field\":\"{}\",\"before\":{},\"after\":{}}}",
            json_escape(&self.corpus),
            self.stream_offset,
            json_escape(&self.record),
            json_escape(&self.field),
            bits(&self.before),
            bits(&self.after),
        )
    }
}

fn json_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch < ' ' => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}

/// A battery's records, read front to back, with expected writes checked as they are read.
pub struct Stream<'a> {
    values: &'a [f64],
    at: usize,
    pub what: String,
    recording: Option<(String, Vec<ExpectedChange>)>,
    // A recording that takes any changed field, not only a hash pair.
    any_field: bool,
}

impl<'a> Stream<'a> {
    pub fn new(values: &'a [f64]) -> Stream<'a> {
        Stream {
            values,
            at: 0,
            what: String::new(),
            recording: None,
            any_field: false,
        }
    }

    /// Record changed hash expectations while consuming the immutable original stream.
    pub fn recording(values: &'a [f64], corpus: &str) -> Stream<'a> {
        Stream {
            values,
            at: 0,
            what: String::new(),
            recording: Some((corpus.to_owned(), Vec::new())),
            any_field: false,
        }
    }

    /// Record every changed expectation: for a battery whose fields are plain values.
    pub fn recording_values(values: &'a [f64], corpus: &str) -> Stream<'a> {
        Stream {
            any_field: true,
            ..Stream::recording(values, corpus)
        }
    }

    pub fn into_recorded_changes(self) -> Vec<ExpectedChange> {
        self.recording.expect("a recording stream").1
    }

    pub fn done(&self) -> bool {
        self.at == self.values.len()
    }

    pub fn f64(&mut self) -> f64 {
        let v = self.values[self.at];
        self.at += 1;
        v
    }

    pub fn take(&mut self, n: usize) -> &'a [f64] {
        let v = &self.values[self.at..self.at + n];
        self.at += n;
        v
    }

    pub fn index(&mut self) -> usize {
        let v = self.f64();
        assert!(
            v >= 0.0 && v.fract() == 0.0,
            "{}: {v} is not an index",
            self.what
        );
        v as usize
    }

    pub fn flag(&mut self) -> bool {
        self.f64() == 1.0
    }

    pub fn vec3(&mut self) -> Vec3 {
        let v = self.take(3);
        Vec3::new(v[0], v[1], v[2])
    }

    pub fn quat(&mut self) -> Quat {
        let v = self.take(4);
        Quat::new(v[0], v[1], v[2], v[3])
    }

    pub fn q(&mut self) -> [f64; 7] {
        self.take(7).try_into().unwrap()
    }

    pub fn opt_vec3(&mut self) -> Option<Vec3> {
        self.flag().then(|| self.vec3())
    }

    pub fn spec(&mut self) -> FingerSpec {
        std::array::from_fn(|_| self.flag().then(|| self.f64()))
    }

    pub fn side(&mut self) -> Side {
        Side::BOTH[self.index()]
    }

    /// Compare an expected value by default; recording mode collects supported changed hashes.
    pub fn same(&mut self, got: &[f64], name: &str) {
        let offset = self.at;
        let want = self.take(got.len());
        let g: Vec<u64> = got.iter().map(|v| v.to_bits()).collect();
        let w: Vec<u64> = want.iter().map(|v| v.to_bits()).collect();
        if let Some((corpus, changes)) = &mut self.recording {
            if !self.any_field {
                assert!(
                    matches!(name, "output" | "state" | "tree" | "armSolverOff"),
                    "{}: recorder cannot patch field {name}",
                    self.what
                );
                assert_eq!(g.len(), 2, "{}: {name} is not a hash pair", self.what);
                let valid_half = |value: f64| {
                    value.is_finite()
                        && value.fract() == 0.0
                        && (0.0..=f64::from(u32::MAX)).contains(&value)
                };
                assert!(
                    want.iter().chain(got).all(|&value| valid_half(value)),
                    "{}: {name} contains a non-u32 hash half: before={want:?} after={got:?}",
                    self.what
                );
            }
            if g != w {
                changes.push(ExpectedChange {
                    corpus: corpus.clone(),
                    stream_offset: offset,
                    record: self.what.clone(),
                    field: name.to_owned(),
                    before: w,
                    after: g,
                });
            }
        } else {
            assert_eq!(g, w, "{}: {name}: {got:?} against {want:?}", self.what);
        }
    }

    pub fn same_flag(&mut self, b: bool, name: &str) {
        self.same(&[f64::from(u8::from(b))], name);
    }

    pub fn same_opt_vec3(&mut self, v: Option<&Vec3>, name: &str) {
        match v {
            Some(v) => self.same(&[1.0, v.x, v.y, v.z], name),
            None => self.same(&[0.0], name),
        }
    }

    pub fn same_spec(&mut self, spec: &FingerSpec, name: &str) {
        for v in spec {
            match v {
                Some(v) => self.same(&[1.0, *v], name),
                None => self.same(&[0.0], name),
            }
        }
    }
}

pub fn halves(h: u64) -> [f64; 2] {
    [(h >> 32) as f64, (h & 0xffff_ffff) as f64]
}

pub fn hash_halves(values: &[f64]) -> [f64; 2] {
    halves(fnv_f64s(values))
}

pub fn present(into: &mut Vec<f64>, v: Option<f64>) {
    match v {
        Some(v) => into.extend([1.0, v]),
        None => into.push(0.0),
    }
}

pub fn present_vec(into: &mut Vec<f64>, v: Option<&Vec3>) {
    match v {
        Some(v) => into.extend([1.0, v.x, v.y, v.z]),
        None => into.push(0.0),
    }
}

pub fn v3(v: &Vec3) -> [f64; 3] {
    [v.x, v.y, v.z]
}

pub fn q4(q: &Quat) -> [f64; 4] {
    [q.x, q.y, q.z, q.w]
}

/// `definitionValues`: a calibration and hand geometry in the solver battery's order.
pub fn definition_values(c: &ArmCalibration, g: &HandGeometryCalibration) -> Vec<f64> {
    let mut v = Vec::new();
    v.extend(v3(&c.upper.axis));
    v.extend(q4(&c.upper.rest));
    v.extend(v3(&c.upper.front));
    v.extend(v3(&c.lower.axis));
    v.extend(q4(&c.lower.rest));
    v.extend(v3(&c.hand.axis));
    v.extend(q4(&c.hand.rest));
    v.extend(v3(&c.hand.palm));
    v.push(c.radial_sign);
    present(&mut v, g.hand_present.map(|p| f64::from(u8::from(p))));
    v.extend([g.metric_scale, g.points.len() as f64]);
    for point in &g.points {
        v.extend([
            point.finger as usize as f64,
            point.joint_index as f64,
            f64::from(u8::from(point.tip)),
        ]);
        match &point.nodes {
            Some(nodes) => {
                v.extend([1.0, nodes.len() as f64]);
                for node in nodes {
                    v.extend(v3(&node.position));
                    v.extend(q4(&node.rest));
                    v.extend(v3(&node.scale));
                    present_vec(&mut v, node.curl_axis.as_ref());
                    present_vec(&mut v, node.splay_axis.as_ref());
                    present(&mut v, node.joint_index.map(|i| i as f64));
                }
            }
            None => v.push(0.0),
        }
        present(&mut v, point.previous_point.map(|i| i as f64));
        present(&mut v, point.last_point.map(|i| i as f64));
    }
    v
}

pub fn configuration_values(c: &ArmConfiguration) -> [f64; 7] {
    [
        c.shoulder_plane,
        c.shoulder_lift,
        c.humeral_rotation,
        c.elbow_flex,
        c.forearm_roll,
        c.wrist_flex,
        c.wrist_dev,
    ]
}

pub fn configuration_of(v: &[f64]) -> ArmConfiguration {
    ArmConfiguration {
        shoulder_plane: v[0],
        shoulder_lift: v[1],
        humeral_rotation: v[2],
        elbow_flex: v[3],
        forearm_roll: v[4],
        wrist_flex: v[5],
        wrist_dev: v[6],
    }
}

pub fn forward_values(r: &ArmForwardResult) -> Vec<f64> {
    let mut out = Vec::with_capacity(42);
    for v in [r.u, r.l, r.h, r.palm, r.elbow, r.wrist] {
        out.extend(v3(&v));
    }
    for q in [
        r.upper_world,
        r.lower_world,
        r.hand_world,
        r.upper_local,
        r.lower_local,
        r.hand_local,
    ] {
        out.extend(q4(&q));
    }
    out
}

pub fn context_values(c: &ArmForwardContext) -> Vec<f64> {
    let mut out = vec![c.side as usize as f64];
    out.extend(v3(&c.shoulder));
    out.extend([c.upper_length, c.lower_length]);
    out.extend(v3(&c.up));
    out.extend(v3(&c.right));
    out.extend(v3(&c.forward));
    out.extend(q4(&c.upper_parent_world));
    out
}

pub fn context_of(s: &mut Stream) -> ArmForwardContext {
    ArmForwardContext {
        side: s.side(),
        shoulder: s.vec3(),
        upper_length: s.f64(),
        lower_length: s.f64(),
        up: s.vec3(),
        right: s.vec3(),
        forward: s.vec3(),
        upper_parent_world: s.quat(),
    }
}

/// `Rig`'s side of `ArmChain`: its clock, limiter switch, rest map, roll tables and helpers.
pub struct ChainPort<'a> {
    pub p: &'a Profile,
    pub rest: &'a [Option<Quat>],
    pub dt: f64,
    pub limits: bool,
    pub fore_roll: &'a mut [f64; 2],
    pub upper_roll: &'a mut [f64; 2],
    pub twists: Option<&'a mut ArmTwists>,
}

impl ArmChainPort for ChainPort<'_> {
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
        self.rest[bone as usize].unwrap_or_default()
    }

    fn record_rolls(&mut self, side: Side, fore: f64, humeral: f64) {
        self.fore_roll[side as usize] = fore;
        self.upper_roll[side as usize] = humeral;
    }

    fn stage_twists(&mut self, graph: &mut Graph, side: Side) {
        if let Some(twists) = self.twists.as_mut() {
            twists.stage(graph, side);
        }
    }
}

/// The constrained arms of a `Rig`, wired and seeded as its constructor does: the base avatar's
/// anatomy, finger axes, humeral fronts and one `ArmDriver` per side.
pub struct Driven {
    pub graph: Graph,
    pub profile: Profile,
    pub anat: ArmAnatomy,
    pub joints: JointTable,
    pub rest: Vec<Option<Quat>>,
    pub twists: Option<ArmTwists>,
    pub hands: Hands,
    pub humeral_front: [Option<Vec3>; 2],
    pub chain: ArmChain,
    pub drivers: [Option<ArmDriver>; 2],
    /// The context each driver was seeded in.
    pub seeded: [Option<ArmForwardContext>; 2],
    /// `Rig.dt`.
    pub dt: f64,
    pub limits: bool,
    /// `Rig.foreRoll` and `Rig.upperRoll`.
    pub fore_roll: [f64; 2],
    pub upper_roll: [f64; 2],
}

impl Driven {
    pub fn new() -> Driven {
        let (graph, profile) = avatar();
        Driven::of(graph, profile)
    }

    pub fn of(mut graph: Graph, profile: Profile) -> Driven {
        graph.update_world_matrix(0, true, true, false);
        let rest = rig_rest(&graph, &profile);
        let twists = ArmTwists::create(&profile, &mut graph);
        let joints = profile.anatomy.clone().unwrap_or_else(JointTable::human);
        let hands = Hands::new(&profile, &mut graph);
        let mut anat = ArmAnatomy::new(&profile, &mut graph);
        let humeral_front = Side::BOTH.map(|s| humeral_front(&profile, &mut graph, s));
        let chain = ArmChain::new(*hands.palm_local(), humeral_front);
        let mut drivers = [None, None];
        let mut seeded = [None, None];
        for side in Side::BOTH {
            let (Some(palm), Some(front)) = (
                hands.palm_local()[side as usize],
                humeral_front[side as usize],
            ) else {
                continue;
            };
            let input = DriverInput {
                profile: &profile,
                side,
                joints: &joints,
                rest: &|i| rest[i as usize],
                finger_axes: &hands.fingers,
                palm_local: palm,
                radial_sign: anat.radial_sign[side as usize],
                humeral_front: front,
                finger_clearance: finger_clearance(&profile, side),
            };
            let Ok(mut driver) = ArmDriver::create(&input, &mut graph) else {
                continue;
            };
            let Some(context) = forward_context(&profile, &mut graph, &mut anat, side) else {
                continue;
            };
            let [u, l, h, n] = actual_arm_pose(&profile, &mut graph, &palm, side);
            if driver.seed_from_pose(&context, &u, &l, &h, &n) {
                drivers[side as usize] = Some(driver);
                seeded[side as usize] = Some(context);
            }
        }
        Driven {
            graph,
            profile,
            anat,
            joints,
            rest,
            twists,
            hands,
            humeral_front,
            chain,
            drivers,
            seeded,
            dt: 1.0 / 60.0,
            limits: true,
            fore_roll: [0.0; 2],
            upper_roll: [0.0; 2],
        }
    }

    /// `rig.aimArmLegacy(side, dirs, twist, palmTarget, palmWeight)`.
    pub fn aim_arm_legacy(
        &mut self,
        side: Side,
        dirs: &[Option<Vec3>; 4],
        twist: f64,
        palm_target: Option<&Vec3>,
        palm_weight: f64,
    ) {
        let mut port = ChainPort {
            p: &self.profile,
            rest: &self.rest,
            dt: self.dt,
            limits: self.limits,
            fore_roll: &mut self.fore_roll,
            upper_roll: &mut self.upper_roll,
            twists: self.twists.as_mut(),
        };
        self.chain.aim_arm_legacy(
            &self.profile,
            &self.joints,
            &mut self.graph,
            &mut self.anat,
            &mut port,
            side,
            dirs,
            twist,
            palm_target,
            palm_weight,
        );
    }

    /// `rig.armForwardContext(side)`.
    pub fn context(&mut self, side: Side) -> ArmForwardContext {
        forward_context(&self.profile, &mut self.graph, &mut self.anat, side)
            .expect("the base avatar has an arm context")
    }

    /// One side's driver and the anatomy it samples, borrowed together.
    pub fn driver(&mut self, side: Side) -> (&mut ArmDriver, &mut ArmAnatomy) {
        (
            self.drivers[side as usize]
                .as_mut()
                .expect("the base avatar has a constrained arm"),
            &mut self.anat,
        )
    }

    /// `driver.captureVolumeFrame()`.
    pub fn capture_volume_frame(&mut self, side: Side) {
        let driver = self.drivers[side as usize].as_mut().unwrap();
        driver.capture_volume_frame(&mut self.graph, &mut self.anat);
    }
}
