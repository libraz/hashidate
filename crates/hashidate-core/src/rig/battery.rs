use super::elbow::ElbowSearch;
use super::girdle::ShoulderGirdle;
use super::legs::GroundedLegs;
use super::point::{PointRequest, PointSolver};
use super::reach::{
    ArmSolution, ReachLinks, near_reach, pole_angle, reach_ref, solve_reach, swivel_of,
};
use super::skeleton::SkeletonRefresh;
use super::spine::{OffsetSlot, SpineOffsets};
use super::testkit::{Context, avatar, graph_hash, rest_of, rest_table};
use crate::anatomy::arm::ArmAnatomy;
use crate::anatomy::joints::JointTable;
use crate::corpus_replay::{Case, Corpus};
use crate::math::{Quat, Vec3};
use crate::profile::{Finger, Side};
use crate::scene::graph::{Graph, flag};

const KINDS: [&str; 20] = [
    "skeleton.build",
    "legs.create",
    "spine.build",
    "anat.build",
    "update",
    "skeleton.run",
    "legs.apply",
    "legs.pivot",
    "spine.commit",
    "spine.eyes",
    "spine.head",
    "girdle.room",
    "girdle.turn",
    "reach.near",
    "reach.ref",
    "reach.solve",
    "reach.pole",
    "reach.swivel",
    "elbow.search",
    "point.solve",
];

struct Step<'c> {
    case: Case<'c>,
    n: usize,
    kind: &'static str,
}

impl Step<'_> {
    fn input(&self, name: &str) -> &[f64] {
        self.case.input(name)
    }

    fn scalar(&self, name: &str) -> f64 {
        self.case.scalar(name, false)
    }

    fn flag(&self, name: &str) -> bool {
        self.scalar(name) == 1.0
    }

    fn vec3(&self, name: &str) -> Vec3 {
        let v = self.input(name);
        Vec3::new(v[0], v[1], v[2])
    }

    fn opt_vec3(&self, name: &str) -> Option<Vec3> {
        self.flag(&format!("{name}.present"))
            .then(|| self.vec3(name))
    }

    fn opt_bool(&self, name: &str) -> Option<bool> {
        self.flag(&format!("{name}.present"))
            .then(|| self.flag(name))
    }

    fn side(&self) -> Side {
        Side::BOTH[self.scalar("side") as usize]
    }

    fn same(&self, got: &[f64], name: &str) {
        let want = self.case.output(name);
        let g: Vec<u64> = got.iter().map(|v| v.to_bits()).collect();
        let w: Vec<u64> = want.iter().map(|v| v.to_bits()).collect();
        assert_eq!(
            g, w,
            "step {} ({}): {name}: {got:?} against {want:?}",
            self.n, self.kind
        );
    }

    fn same_vec(&self, v: &Vec3, name: &str) {
        self.same(&[v.x, v.y, v.z], name);
    }

    fn same_bool(&self, b: bool, name: &str) {
        self.same(&[if b { 1.0 } else { 0.0 }], name);
    }

    fn same_option(&self, v: Option<f64>, name: &str) {
        self.same_bool(v.is_some(), "ok");
        self.same(&[v.unwrap_or(0.0)], name);
    }

    fn same_touched(&self, g: &Graph) {
        let len = self.case.output("touched.len")[0] as usize;
        for k in 0..len {
            let at = |field: &str| format!("touched[{k}].{field}");
            let node = self.case.output(&at("node"))[0] as usize;
            self.same(&g.position[3 * node..3 * node + 3], &at("position"));
            self.same(&g.quaternion[4 * node..4 * node + 4], &at("quaternion"));
            self.same(
                &g.matrix_world[16 * node..16 * node + 16],
                &at("matrixWorld"),
            );
            let dirty = g.flags[node] & flag::MATRIX_WORLD_NEEDS_UPDATE != 0;
            self.same_bool(dirty, &at("matrixWorldNeedsUpdate"));
        }
    }

    fn same_solution(&self, o: &ArmSolution) {
        self.same_vec(&o.links.upper_arm, "upperArm");
        self.same_vec(&o.links.lower_arm, "lowerArm");
        self.same_vec(&o.swivel_dir, "swivelDir");
    }
}

fn quat(q: &Quat) -> [f64; 4] {
    [q.x, q.y, q.z, q.w]
}

#[test]
fn replays_the_ts_rig_bit_for_bit() {
    let corpus = Corpus::load("rig-a-battery");
    let (mut g, p) = avatar();
    let rest = rest_table(&g);
    let joints = JointTable::human();
    let mut skeleton = None;
    let mut legs = None;
    let mut spine = None;
    let mut anat: Option<ArmAnatomy> = None;
    let girdle = ShoulderGirdle::new();
    let elbow = ElbowSearch::new();
    let point = PointSolver::new();
    let mut slots = [ArmSolution::default(); 4];
    let mut seen = [0; 20];

    for (n, case) in corpus.iter().enumerate() {
        let k = case.scalar("kind", false) as usize;
        seen[k] += 1;
        let s = Step {
            case,
            n,
            kind: KINDS[k],
        };
        if s.flag("set.present") {
            let node = s.scalar("set.node") as usize;
            g.position[3 * node..3 * node + 3].copy_from_slice(s.input("set.position"));
            g.quaternion[4 * node..4 * node + 4].copy_from_slice(s.input("set.quaternion"));
        }
        if s.flag("update") {
            g.update_matrix_world(0, true);
        }
        match s.kind {
            "skeleton.build" => {
                let refresh = SkeletonRefresh::new(&g, 0);
                let list = |v: &[u32]| {
                    let mut out = vec![v.len() as f64];
                    out.extend(v.iter().map(|&i| f64::from(i)));
                    out
                };
                let names = |name: &str, len: usize| {
                    let mut out = vec![s.case.output(&format!("{name}.len"))[0]];
                    for i in 0..len {
                        out.push(s.case.output(&format!("{name}[{i}]"))[0]);
                    }
                    out
                };
                assert_eq!(list(&refresh.path), names("path", refresh.path.len()));
                assert_eq!(
                    list(&refresh.subtrees),
                    names("subtrees", refresh.subtrees.len())
                );
                skeleton = Some(refresh);
            }
            "legs.create" => {
                let created =
                    GroundedLegs::create(&p, &mut g, &rest_of(&rest)).expect("grounded legs");
                for (i, side) in ["L", "R"].iter().enumerate() {
                    let state = &created.legs[i];
                    let at = |field: &str| format!("legs.{side}.{field}");
                    s.same_vec(&state.knee_pole, &at("kneePole"));
                    s.same_vec(&state.anchor_root, &at("anchorRoot"));
                    s.same(&[state.soft_zone], &at("softZone"));
                    s.same(&[state.upper_length], &at("upperLength"));
                    s.same(&[state.lower_length], &at("lowerLength"));
                }
                legs = Some(created);
            }
            "spine.build" => {
                let built = SpineOffsets::new(&p, &mut g);
                for slot in OffsetSlot::ALL {
                    let name =
                        ["hips", "spine", "chest", "neck", "head", "eye.L", "eye.R"][slot as usize];
                    let q = built.basis_q(slot);
                    s.same_bool(q.is_some(), &format!("basis.{name}.present"));
                    if let Some(q) = q {
                        s.same(&quat(&q), &format!("basis.{name}"));
                    }
                }
                spine = Some(built);
            }
            "anat.build" => {
                let a = anat.get_or_insert_with(|| ArmAnatomy::new(&p, &mut g));
                s.same_bool(a.update(&mut g), "ok");
            }
            "update" => g.update_matrix_world(0, true),
            "skeleton.run" => skeleton.as_ref().unwrap().run(&mut g),
            "legs.apply" => {
                let refresh = if s.flag("refresh") {
                    skeleton.as_ref()
                } else {
                    None
                };
                let ok = legs.as_mut().unwrap().apply(
                    &p,
                    &mut g,
                    s.scalar("rise"),
                    s.scalar("yaw"),
                    refresh,
                );
                s.same_bool(ok, "ok");
                s.same_touched(&g);
            }
            "legs.pivot" => {
                let pivot = legs.as_ref().unwrap().stance_pivot(&mut g);
                s.same_vec(&pivot, "value3");
            }
            "spine.commit" => {
                let spine = spine.as_mut().unwrap();
                spine.clear();
                for i in 0..s.scalar("adds.len") as usize {
                    let slot = OffsetSlot::ALL[s.scalar(&format!("adds[{i}].slot")) as usize];
                    let o = s.input(&format!("adds[{i}].offset"));
                    spine.add(slot, o[0], o[1], o[2]);
                }
                spine.commit(&p, &mut g, &rest_of(&rest));
                s.same_touched(&g);
            }
            "spine.eyes" => {
                spine
                    .as_ref()
                    .unwrap()
                    .commit_eyes(&p, &mut g, &rest_of(&rest));
                s.same_touched(&g);
            }
            "spine.head" => {
                let mut q = Quat::default();
                let ok = spine.as_ref().unwrap().read_head_offset(&p, &mut g, &mut q);
                s.same_bool(ok, "ok");
                s.same(&quat(&q), "q");
            }
            "girdle.room" => {
                let d = s.input("dir");
                let mut turn = s.vec3("turn");
                girdle.girdle_room(
                    &p,
                    &joints,
                    &mut g,
                    s.side(),
                    &s.vec3("target"),
                    &[d[0], d[1], d[2]],
                    s.scalar("weight"),
                    &mut turn,
                );
                s.same_vec(&turn, "value3");
            }
            "girdle.turn" => {
                let d = s.input("dir");
                let mut dir = [d[0], d[1], d[2]];
                girdle.turn_girdle(&mut dir, &s.vec3("turn"));
                s.same(&dir, "value3");
            }
            "reach.near" => {
                s.same(
                    &[near_reach(s.scalar("la"), s.scalar("lf"), &joints)],
                    "value",
                );
            }
            "reach.ref" => {
                let mut perp = Vec3::default();
                reach_ref(
                    &mut g,
                    anat.as_mut().unwrap(),
                    &s.vec3("n"),
                    &mut perp,
                    s.opt_bool("framed"),
                );
                s.same_vec(&perp, "value3");
            }
            "reach.solve" => {
                let mut links = ReachLinks::default();
                let ok = solve_reach(
                    &p,
                    &joints,
                    &mut g,
                    anat.as_mut().unwrap(),
                    s.side(),
                    &s.vec3("target"),
                    s.scalar("angle"),
                    &mut links,
                    s.opt_bool("framed"),
                );
                s.same_bool(ok, "ok");
                s.same_vec(&links.upper_arm, "upperArm");
                s.same_vec(&links.lower_arm, "lowerArm");
            }
            "reach.pole" => {
                let a = pole_angle(
                    &p,
                    &mut g,
                    anat.as_mut().unwrap(),
                    Side::R,
                    &s.vec3("target"),
                    &s.vec3("pole"),
                );
                s.same_option(a, "value");
            }
            "reach.swivel" => {
                let a = swivel_of(
                    &mut g,
                    anat.as_mut().unwrap(),
                    &s.vec3("n"),
                    &s.vec3("w"),
                    s.opt_bool("framed"),
                );
                s.same_option(a, "value");
            }
            "elbow.search" => {
                let mut ctx = Context {
                    p: &p,
                    joints: &joints,
                    dt: s.scalar("dt"),
                };
                let (hand_dir, palm_n, pole) = (
                    s.opt_vec3("handDir"),
                    s.opt_vec3("palmN"),
                    s.opt_vec3("pole"),
                );
                let slot = &mut slots[s.scalar("slot") as usize];
                let strain = elbow.search(
                    &p,
                    &mut g,
                    anat.as_mut().unwrap(),
                    &mut ctx,
                    s.side(),
                    &s.vec3("target"),
                    hand_dir.as_ref(),
                    palm_n.as_ref(),
                    slot,
                    pole.as_ref(),
                );
                s.same_option(strain, "value");
                s.same_solution(slot);
            }
            "point.solve" => {
                let mut ctx = Context {
                    p: &p,
                    joints: &joints,
                    dt: s.scalar("dt"),
                };
                let request = PointRequest {
                    azimuth: Some(s.scalar("azimuth")),
                    elevation: Some(s.scalar("elevation")),
                    extent: s.flag("extent.present").then(|| s.scalar("extent")),
                    finger: s
                        .flag("finger.present")
                        .then(|| Finger::ALL[s.scalar("finger") as usize]),
                    point: s.opt_vec3("point"),
                    palm: s.opt_vec3("palm"),
                };
                let profile = &p;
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
                let slot = &mut slots[s.scalar("slot") as usize];
                let ok = point.solve(
                    &p,
                    &joints,
                    &mut g,
                    anat.as_mut().unwrap(),
                    &mut search,
                    s.side(),
                    &request,
                    slot,
                );
                s.same_bool(ok, "ok");
                s.same_solution(slot);
                s.same_vec(&slot.hand, "hand");
                s.same_vec(&slot.palm, "palm");
                s.same_vec(&slot.tip, "tip");
                s.same(&[slot.twist], "twist");
                s.same(&[slot.strain.unwrap_or(0.0)], "value");
            }
            other => panic!("unknown step {other}"),
        }
        let h = graph_hash(&g);
        s.same(&[(h >> 32) as f64, (h & 0xffff_ffff) as f64], "hash");
    }
    assert_eq!(
        seen,
        [1, 1, 1, 2, 2, 1, 7, 1, 2, 1, 1, 3, 3, 1, 4, 5, 4, 2, 8, 8]
    );
}
