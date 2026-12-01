//! Builds the base synthetic avatar of `hashidate-core/tests/corpora/avatar-base` through the
//! same calls the facade makes, and runs one frame of them: a wiring check, not a parity one.

use super::*;
use crate::profile::*;
use crate::scene::{hd_scene_build, hd_scene_free, hd_scene_new};
use hashidate_core::math::Mat4;
use hashidate_core::rig::hand_geometry::HandGeometryPoint;
use hashidate_core::scene::graph::{RECORD, flag};

const SLOTS: [&str; 23] = [
    "hips",
    "spine",
    "chest",
    "neck",
    "head",
    "eye.L",
    "eye.R",
    "shoulder.L",
    "shoulder.R",
    "upperArm.L",
    "upperArm.R",
    "lowerArm.L",
    "lowerArm.R",
    "hand.L",
    "hand.R",
    "upperLeg.L",
    "upperLeg.R",
    "lowerLeg.L",
    "lowerLeg.R",
    "foot.L",
    "foot.R",
    "toe.L",
    "toe.R",
];
const FINGERS: [&str; 5] = ["thumb", "index", "middle", "ring", "little"];
const SIDES: [&str; 2] = ["L", "R"];
const LIMB: [&str; 6] = ["upper", "lower", "thigh", "shin", "pitch", "proximal"];
const TWISTS: [&str; 4] = ["upperArm.L", "upperArm.R", "lowerArm.L", "lowerArm.R"];

/// `avatar-base.json`'s named arrays over `avatar-base.bin`.
struct Base {
    index: Vec<(String, String, usize, usize)>,
    bytes: Vec<u8>,
}

fn field<'a>(entry: &'a str, key: &str) -> &'a str {
    let at = entry.find(&format!("\"{key}\"")).unwrap() + key.len() + 2;
    let rest = entry[at..].trim_start_matches([':', ' ', '"']);
    rest.split(['"', ',', '\n', '}']).next().unwrap().trim()
}

impl Base {
    fn load() -> Base {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../hashidate-core/tests/corpora"
        );
        let json = std::fs::read_to_string(format!("{dir}/avatar-base.json")).unwrap();
        let index = json
            .split('{')
            .skip(2)
            .map(|e| {
                let n = |k| field(e, k).parse().unwrap();
                (
                    field(e, "name").to_owned(),
                    field(e, "kind").to_owned(),
                    n("offset"),
                    n("len"),
                )
            })
            .collect();
        let bytes = std::fs::read(format!("{dir}/avatar-base.bin")).unwrap();
        Base { index, bytes }
    }

    fn raw(&self, name: &str, kind: &str, width: usize) -> Option<Vec<&[u8]>> {
        let (_, k, offset, len) = self.index.iter().find(|e| e.0 == name)?;
        assert_eq!(k, kind, "{name}");
        Some(
            self.bytes[*offset..offset + len * width]
                .chunks(width)
                .collect(),
        )
    }

    fn u32(&self, name: &str) -> Option<Vec<u32>> {
        let raw = self.raw(name, "u32", 4)?;
        Some(
            raw.iter()
                .map(|c| u32::from_le_bytes((*c).try_into().unwrap()))
                .collect(),
        )
    }

    fn f64(&self, name: &str) -> Option<Vec<f64>> {
        let raw = self.raw(name, "f64", 8)?;
        Some(
            raw.iter()
                .map(|c| f64::from_le_bytes((*c).try_into().unwrap()))
                .collect(),
        )
    }

    fn f32(&self, name: &str) -> Option<Vec<f32>> {
        let raw = self.raw(name, "f32", 4)?;
        Some(
            raw.iter()
                .map(|c| f32::from_le_bytes((*c).try_into().unwrap()))
                .collect(),
        )
    }

    fn one(&self, name: &str) -> Option<f64> {
        self.f64(name).map(|v| v[0])
    }
}

fn mat4(s: &[f64], i: usize) -> Mat4 {
    Mat4::from_elements(s[16 * i..16 * i + 16].try_into().unwrap())
}

/// The node table, registered as `SceneGraph` registers it.
fn scene(base: &Base) -> u32 {
    let get = |name: &str| base.f64(name).unwrap();
    let kind = base.u32("node.kind").unwrap();
    let parent = base.u32("node.parent").unwrap();
    let flags = base.u32("node.flags").unwrap();
    let (position, quaternion, scale, pivot) = (
        get("node.position"),
        get("node.quaternion"),
        get("node.scale"),
        get("node.pivot"),
    );
    let (matrix, world) = (get("node.matrix"), get("node.matrixWorld"));
    let meshes = base.u32("skinned.node").unwrap();
    let bind_mode = base.u32("skinned.bindMode").unwrap();
    let counts = base.u32("skeleton.boneCount").unwrap();
    let bones = base.u32("skeleton.bones").unwrap();
    let (bind, bind_inverse) = (get("skinned.bindMatrix"), get("skinned.bindMatrixInverse"));
    let inverses = get("skeleton.boneInverses");
    let h = hd_scene_new(
        kind.len() as u32,
        meshes.len() as u32,
        counts.len() as u32,
        bones.len() as u32,
    );
    with_scenes(|scenes| {
        let g = &mut scenes.get(h).graph;
        let mut record = [0.0; RECORD];
        for i in 0..kind.len() {
            record[0..3].copy_from_slice(&position[3 * i..3 * i + 3]);
            record[3..7].copy_from_slice(&quaternion[4 * i..4 * i + 4]);
            record[7..10].copy_from_slice(&scale[3 * i..3 * i + 3]);
            record[10..13].copy_from_slice(&pivot[3 * i..3 * i + 3]);
            record[13..29].copy_from_slice(&matrix[16 * i..16 * i + 16]);
            record[29..45].copy_from_slice(&world[16 * i..16 * i + 16]);
            let mut f = flags[i] as u8;
            match kind[i] {
                1 => f |= flag::BONE,
                3 => {
                    f |= flag::SKINNED;
                    let m = meshes.iter().position(|&n| n as usize == i).unwrap();
                    if bind_mode[m] == 1 {
                        f |= flag::DETACHED;
                    }
                }
                _ => {}
            }
            g.push_node(parent[i], f, &record);
        }
        for (m, &node) in meshes.iter().enumerate() {
            g.push_mesh(node, &mat4(&bind, m), &mat4(&bind_inverse, m));
        }
        let mut b = 0;
        for &count in &counts {
            g.push_skeleton();
            for _ in 0..count {
                g.push_bone(bones[b], &mat4(&inverses, b));
                b += 1;
            }
        }
    });
    hd_scene_build(h);
    h
}

/// The profile, assembled through `hd_profile_*` as the facade assembles it.
fn profile(base: &Base) -> *mut Builder {
    let p = hd_profile_new();
    // SAFETY: `p` is live until handed to `hd_rig_new`, and the scratch and the buffers the
    // calls return are written within their lengths.
    unsafe {
        for (i, slot) in SLOTS.iter().enumerate() {
            let node = base.u32(&format!("profile.bones.{slot}")).unwrap()[0];
            hd_profile_bone(p, i as u32, node);
            if let Some(d) = base.f64(&format!("profile.restDir.{slot}")) {
                hd_profile_rest_dir(p, i as u32, d[0], d[1], d[2]);
            }
        }
        for (s, side) in SIDES.iter().enumerate() {
            for (f, finger) in FINGERS.iter().enumerate() {
                let Some(chain) = base.u32(&format!("profile.fingerBones.{finger}.{side}")) else {
                    continue;
                };
                hd_profile_finger(p, s as u32, f as u32, chain.len() as u32);
                for (i, &node) in chain.iter().enumerate() {
                    let d = base
                        .f64(&format!("profile.restDir.{finger}.{side}.{i}"))
                        .unwrap();
                    hd_profile_finger_bone(p, s as u32, f as u32, i as u32, node, d[0], d[1], d[2]);
                }
            }
            for (k, key) in LIMB.iter().enumerate() {
                if let Some(v) = base.one(&format!("profile.limb.{key}.{side}")) {
                    hd_profile_limb(p, s as u32, k as u32, v);
                }
            }
            for (f, finger) in FINGERS.iter().enumerate() {
                if let Some(v) = base.one(&format!("profile.limb.tip.{side}.{finger}")) {
                    hd_profile_limb(p, s as u32, 6 + f as u32, v);
                }
            }
        }
        hd_profile_side_sign(p, base.one("profile.sideSign").unwrap());
        let scratch = std::slice::from_raw_parts_mut(hd_profile_scratch(p), 16);
        let mut at = 0;
        for name in ["origin", "right", "up", "forward"] {
            scratch[at..at + 3]
                .copy_from_slice(&base.f64(&format!("profile.face.{name}")).unwrap());
            at += 3;
        }
        scratch[12] = base.one("profile.face.ipd").unwrap();
        let mouth = base.f64("profile.face.mouth");
        if let Some(m) = &mouth {
            scratch[13..16].copy_from_slice(m);
        }
        hd_profile_face(p, u32::from(mouth.is_some()));
        for (k, name) in ["right", "up", "forward"].iter().enumerate() {
            scratch[3 * k..3 * k + 3]
                .copy_from_slice(&base.f64(&format!("profile.body.{name}")).unwrap());
        }
        let span = base.one("profile.body.span");
        scratch[9] = span.unwrap_or(0.0);
        hd_profile_body(p, u32::from(span.is_some()));
        for (k, slot) in TWISTS.iter().enumerate() {
            let node = |f: &str| {
                base.u32(&format!("profile.armTwists.{slot}.{f}"))
                    .map(|v| v[0])
            };
            if let Some(primary) = node("primary") {
                hd_profile_arm_twist(
                    p,
                    k as u32,
                    primary,
                    node("next").unwrap(),
                    node("helper").unwrap(),
                );
            }
        }
        for (part, name) in ["torso", "head"].iter().enumerate() {
            let one = |f: &str| base.one(&format!("measure.{name}.{f}")).unwrap();
            let r = base.f32(&format!("measure.{name}.r"));
            let cells = r.as_ref().map_or(0, Vec::len);
            let out = hd_profile_volume(
                p,
                part as u32,
                u32::from(r.is_some()),
                cells as u32,
                one("bands"),
                one("sectors"),
                one("top"),
                one("bottom"),
                one("radius"),
            );
            if let Some(r) = r {
                std::slice::from_raw_parts_mut(out, cells).copy_from_slice(&r);
            }
        }
        let pos = base.f32("measure.face.pos").unwrap();
        let nrm = base.f32("measure.face.nrm").unwrap();
        let out = hd_profile_face_skin(p, (pos.len() / 3) as u32);
        std::slice::from_raw_parts_mut(out, pos.len()).copy_from_slice(&pos);
        std::slice::from_raw_parts_mut(hd_profile_face_normals(p), nrm.len()).copy_from_slice(&nrm);
    }
    p
}

fn finite(values: &[f64]) -> bool {
    values.iter().all(|v| v.is_finite())
}

#[test]
fn the_base_avatar_runs_one_frame_through_the_exports() {
    let base = Base::load();
    let scene = scene(&base);
    let p = profile(&base);
    // SAFETY: every handle below is live until freed at the end, and each scratch is read
    // and written within SCRATCH.
    unsafe {
        let h = hd_rig_new(scene, p);
        let layout = std::slice::from_raw_parts(hd_rig_layout(h), LAYOUT);
        let rig = &handle(h).rig;
        assert_eq!(layout[1], addr(rig.anat.right()));
        assert_eq!(layout[4], addr(rig.anat.axis_o()));
        assert_eq!(layout[6], ptr(&rig.fore_roll));
        assert_ne!(layout[8], 0, "palmLocal.L");
        assert_eq!(layout[23], 1, "face");
        assert_eq!(layout[25], 0, "armSolverOff");
        assert_eq!(layout[22] as usize, size_of::<HandGeometryPoint>());
        for side in 0..2 {
            assert_ne!(layout[14 + side], 0, "contact");
            assert_ne!(layout[18 + side], 0, "shape");
            assert!(layout[12 + side] > 0, "shape capacity");
            assert_ne!(hd_rig_arm_driver(h, side as u32), 0);
            assert_ne!(hd_rig_last_accepted_hand_pose(h, side as u32), 0);
        }
        assert_eq!(hd_rig_limits_enabled(h), 1);

        hd_rig_set_dt(h, 1.0 / 60.0);
        assert_eq!(hd_rig_dt(h), 1.0 / 60.0);
        let tx = hd_rig_new_transaction(h, 0.12);
        let buffer = std::slice::from_raw_parts_mut(hd_rig_tx_buffer(tx), TX_BUFFER);
        for side in 0..2u32 {
            let q = hd_rig_arm_driver(h, side);
            assert_eq!(
                q,
                ptr(&handle(h).rig.arm_driver(side_of(side)).unwrap().accepted_q)
            );
            let accepted = handle(h).rig.arm_driver(side_of(side)).unwrap().accepted_q;
            buffer[TX_Q..TX_Q + 7].copy_from_slice(&accepted);
            hd_rig_tx_reset_route(tx, side);
        }

        // One frame, in the order Body makes the calls.
        hd_rig_tx_begin_frame(tx);
        hd_rig_reset(h);
        hd_rig_add_offset(h, 2, 0.02, 0.01, 0.0);
        hd_rig_add_offset(h, 4, 0.0, 0.05, 0.0);
        hd_rig_commit_spine(h);
        hd_rig_plant_legs(h, 0.0, 0.0, 0);
        assert_eq!(hd_rig_anat_update(h), 1);
        assert_eq!(hd_rig_begin_body_arm_frame(h), 1);
        assert_eq!(hd_rig_frame_ready(h), 1);
        let s = std::slice::from_raw_parts_mut(hd_rig_scratch(h), SCRATCH);
        s[0..3].copy_from_slice(&[0.0, -1.0, 0.2]);
        hd_rig_frame_to_world(h, 1, 0, 0.0, 2);
        let world = v3(s, 3);
        assert!((world.length() - 1.0).abs() < 1e-12);
        s[0..3].copy_from_slice(&[world.x, world.y, world.z]);
        hd_rig_frame_to_character(h, 1, 1);
        assert!((s[3] - 0.0).abs() < 1e-9 && (s[4] + 1.0 / 1.04f64.sqrt()).abs() < 1e-9);
        for side in 0..2u32 {
            let state = *handle(h).rig.accepted_arm_state(side_of(side));
            assert_eq!(
                hd_rig_accepted_arm_state(h, side),
                addr(handle(h).rig.accepted_arm_state(side_of(side)))
            );
            let s = side as usize;
            for slot in 0..4 {
                buffer[12 * s + 3 * slot..12 * s + 3 * slot + 3]
                    .copy_from_slice(&state.directions[slot]);
            }
            buffer[24 + 3 * s..27 + 3 * s].copy_from_slice(&state.palm);
            buffer[30 + s] = 1.0;
            buffer[32 + s] = 0.0;
            buffer[34 + 5 * s..39 + 5 * s].copy_from_slice(&state.curls);
            buffer[44 + 5 * s..49 + 5 * s].copy_from_slice(&state.spread);
        }
        let notes = hd_rig_tx_commit(tx, h, 1.0 / 60.0, 0.0, 0.0);
        assert!(notes <= 2);
        for k in 0..notes as usize {
            assert!(finite(
                &buffer[TX_NOTES + NOTE * k..TX_NOTES + NOTE * (k + 1)]
            ));
        }
        assert!(buffer[TX_WORK + 1] >= 2.0, "both arms validated");
        hd_rig_commit_eyes(h);
        s[0..4].copy_from_slice(&[0.0, 0.0, 0.0, 1.0]);
        assert_eq!(hd_rig_read_head_offset(h), 1);
        assert!(finite(&s[0..4]));

        // The queries motion makes between those calls.
        let shoulder = with_scenes(|g| {
            let g = &mut g.get(scene).graph;
            let upper = handle(h).rig.p.bones[9];
            g.update_world_matrix(upper, true, false, false);
            g.world_position(upper)
        });
        let fwd = *handle(h).rig.anat.fwd();
        s[0..3].copy_from_slice(&[
            shoulder.x + 0.3 * fwd.x,
            shoulder.y + 0.3 * fwd.y,
            shoulder.z + 0.3 * fwd.z,
        ]);
        s[9..9 + SOLUTION].fill(0.0);
        assert_eq!(hd_rig_solve_reach_natural(h, 1, 0, 0), 1);
        assert!(finite(&s[9..9 + SOLUTION]));
        assert_eq!(hd_rig_measure(h, 1), 1);
        assert!(finite(&handle(h).readings));
        s[0..10].fill(0.0);
        assert_eq!(
            hd_rig_predict_hand_contact(h, 1, 0, 1, 0, 3, 0.0, 0x1f, 0x1f),
            1
        );
        hd_rig_face_refresh(h);
        let head = handle(h).rig.p.bones[4];
        let at = with_scenes(|g| g.get(scene).graph.world_position(head));
        hd_rig_face_sample(h, at.x, at.y, at.z + 0.2);
        assert!(finite(&s[0..5]));
        let points = hd_rig_finger_shape(h, 1);
        assert!(points > 0 && points <= layout[13]);
        assert!(finite(&handle(h).shape[1][..3 * points as usize]));
        assert_eq!(
            hd_rig_finger_frame(h, 1),
            addr(handle(h).rig.finger_frame(Side::R))
        );
        assert!(hd_rig_finger_clearance(h, 1) > 0.0);

        let buf = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ];
        let mut buf = buf;
        assert_eq!(hd_rig_hand_frame(buf.as_mut_ptr()), 1);
        assert!(finite(&buf));

        hd_rig_free_transaction(tx);
        hd_rig_free(h);
    }
    hd_scene_free(scene);
}

fn side_of(code: u32) -> Side {
    side(code)
}

#[test]
#[should_panic(expected = "tri-state code 3 out of range")]
fn a_code_out_of_range_traps() {
    tristate(3);
}
