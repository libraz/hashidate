//! `tests/corpora/arm-battery`: the TS `ArmAnatomy` on the base avatar through a fixed run
//! of its queries, replayed step by step on the port. The recording is a fixed golden.
use super::super::face::FaceSurfaceSample;
use super::super::testkit::body;
use super::super::volumes::{BodyClearance, make_body_volume_frame, make_clearances};
use super::*;
use crate::corpus_replay::{Case, Corpus};

fn vec3(s: &[f64]) -> Vec3 {
    Vec3::new(s[0], s[1], s[2])
}

fn same(got: &[f64], want: &[f64], what: &str, step: usize) {
    let g: Vec<u64> = got.iter().map(|v| v.to_bits()).collect();
    let w: Vec<u64> = want.iter().map(|v| v.to_bits()).collect();
    assert_eq!(g, w, "step {step}: {what}: {got:?} against {want:?}");
}

fn same_vec(got: &Vec3, case: &Case, name: &str, step: usize) {
    same(&[got.x, got.y, got.z], case.output(name), name, step);
}

fn flag(b: bool) -> f64 {
    if b { 1.0 } else { 0.0 }
}

fn row(got: (bool, f64, Vec3), case: &Case, name: &str, step: usize) {
    let (valid, distance, n) = got;
    same(
        &[flag(valid), distance, n.x, n.y, n.z],
        &[
            case.output(&format!("{name}.valid")),
            case.output(&format!("{name}.distance")),
            case.output(&format!("{name}.normal")),
        ]
        .concat(),
        name,
        step,
    );
}

fn clearance(r: &BodyClearance) -> (bool, f64, Vec3) {
    (r.valid, r.distance, r.normal)
}

#[test]
fn replays_the_ts_anatomy_bit_for_bit() {
    let corpus = Corpus::load("arm-battery");
    let mut b = body();
    let mut kinds = [0; 4];
    for (step, case) in corpus.iter().enumerate() {
        let kind = case.scalar("kind", false) as usize;
        kinds[kind] += 1;
        match kind {
            // frame
            0 => {
                same(
                    &b.anat.radial_sign,
                    case.output("radialSign"),
                    "radialSign",
                    step,
                );
                same_vec(b.anat.up(), &case, "up", step);
                same_vec(b.anat.fwd(), &case, "fwd", step);
                same_vec(b.anat.right(), &case, "right", step);
                same_vec(b.anat.axis_o(), &case, "axisO", step);
            }
            // pose
            1 => {
                let side = Side::BOTH[case.scalar("side", false) as usize];
                let (mut u, mut l, mut h) = (
                    vec3(case.input("u")),
                    vec3(case.input("l")),
                    vec3(case.input("h")),
                );
                let palm = vec3(case.input("palm"));
                let palm = (case.scalar("palm.present", false) == 1.0).then_some(&palm);
                b.place_arm(side);
                let m = *b.anat.measure(
                    side,
                    &u,
                    &l,
                    &h,
                    palm,
                    case.scalar("forearmRoll", false),
                    case.scalar("humeralRoll", false),
                );
                let measured = [
                    ("elevation", m.elevation),
                    ("plane", m.plane),
                    ("rotation", m.rotation),
                    ("elbow", m.elbow),
                    ("forearm", m.forearm),
                    ("wristFlex", m.wrist_flex),
                    ("wristDev", m.wrist_dev),
                    ("torso", m.torso),
                    ("inboard", m.inboard),
                    ("rotationRead", m.rotation_read),
                ];
                for (name, value) in measured {
                    let name = format!("measure.{name}");
                    same(&[value], case.output(&name), &name, step);
                }
                same(&[b.anat.cost()], case.output("cost"), "cost", step);
                b.anat.clamp(side, &mut u, &mut l, &mut h, palm);
                same_vec(&u, &case, "clamp.u", step);
                same_vec(&l, &case, "clamp.l", step);
                same_vec(&h, &case, "clamp.h", step);
                let (mut u, mut l, mut h) = (
                    vec3(case.input("clear.u")),
                    vec3(case.input("clear.l")),
                    vec3(case.input("clear.h")),
                );
                let moved = b.anat.clear_hand(side, &mut u, Some(&mut l), Some(&mut h));
                same(&[flag(moved)], case.output("clearHand"), "clearHand", step);
                same_vec(&u, &case, "clearHand.u", step);
                same_vec(&l, &case, "clearHand.l", step);
                same_vec(&h, &case, "clearHand.h", step);
            }
            // volume
            2 => {
                let mut frame = make_body_volume_frame();
                b.anat.capture_volume_frame(&mut frame);
                let mut p = vec3(case.input("point"));
                let mut rows = make_clearances();
                b.anat.sample_volume_clearances(&frame, &p, &mut rows);
                row(clearance(&rows[0]), &case, "torso", step);
                row(clearance(&rows[1]), &case, "head", step);
                let depth = b.anat.surface(&mut p);
                same(
                    &[depth],
                    case.output("surface.depth"),
                    "surface.depth",
                    step,
                );
                same_vec(&p, &case, "surface.point", step);
            }
            // face
            _ => {
                let face = b.anat.face_mut().unwrap();
                face.refresh(&mut b.graph);
                let mut s = FaceSurfaceSample::default();
                face.sample(&vec3(case.input("point")), &mut s);
                row((s.valid, s.distance, s.normal), &case, "face", step);
            }
        }
    }
    assert_eq!(kinds, [1, 24, 16, 16]);
}
