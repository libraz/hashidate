use super::super::arm::ArmAnatomy;
use super::super::joints::{HAND_CONTACT, TORSO_SAMPLES};
use super::super::testkit::{Body, arm_of, body, body_of, close, graph_and_profile};
use super::*;
use crate::corpus_replay::AvatarBase;
use crate::math::f::{CBRT_EPSILON, js_max};
use crate::profile::{Side, base};
use core::f64::consts::PI;

struct Subject {
    b: Body,
    volumes: BodyVolumes,
}

/// `buildSubject`: the base avatar turned and scaled, its anatomy, and a second
/// `BodyVolumes` over the anatomy's axes.
fn subject(yaw: f64, scale: f64) -> Subject {
    let (graph, profile) = graph_and_profile(yaw, scale);
    let mut b = body_of(graph, profile);
    let chest = b.chest();
    let (up, right, fwd) = (*b.anat.up(), *b.anat.right(), *b.anat.fwd());
    let mut volumes = BodyVolumes::new(
        &b.profile,
        &mut b.graph,
        b.profile.body.as_ref(),
        up,
        right,
        fwd,
    );
    volumes.update(&mut b.graph, chest);
    Subject { b, volumes }
}

fn captured(volumes: &BodyVolumes) -> BodyVolumeFrame {
    let mut frame = make_body_volume_frame();
    volumes.capture_volume_frame(&mut frame);
    frame
}

fn at(o: &Vec3, steps: &[(&Vec3, f64)]) -> Vec3 {
    let mut p = *o;
    for (v, s) in steps {
        p.add_scaled_vector(v, *s);
    }
    p
}

fn component(v: &mut Vec3, axis: usize) -> &mut f64 {
    match axis {
        0 => &mut v.x,
        1 => &mut v.y,
        _ => &mut v.z,
    }
}

#[test]
fn construction_reads_the_frames_the_measurements_were_taken_in() {
    // The recorded tables are only right in the frame TS measured them in, so the frame
    // construction reads has to be that one, bit for bit.
    let avatar = AvatarBase::load();
    let mut graph = base::graph(&avatar);
    let profile = base::profile(&avatar);
    graph.update_world_matrix(0, true, true, false);
    let anat = ArmAnatomy::new(&profile, &mut graph);
    let [torso, head] = anat.body().measured_frames;
    for (name, got) in [("torso", torso.unwrap()), ("head", head.unwrap())] {
        let want = base::measured_frame(&avatar, name);
        for (g, w) in [got.o, got.up, got.right, got.fwd].iter().zip(&want) {
            assert_eq!(
                [g.x.to_bits(), g.y.to_bits(), g.z.to_bits()],
                [w.x.to_bits(), w.y.to_bits(), w.z.to_bits()],
                "{name}"
            );
        }
    }
    // `measureTorso` fixes the trunk's height range the measurement was binned over.
    let torso = anat.body().torso.as_ref().unwrap();
    let recorded = profile.measured.torso.as_ref().unwrap();
    assert_eq!(torso, recorded);
    let base = BodyVolumes::measure_torso(&profile, &mut graph, profile.body.as_ref()).unwrap();
    assert_eq!(base.top.to_bits(), recorded.top.to_bits());
    assert_eq!(base.bottom.to_bits(), recorded.bottom.to_bits());
    assert!(anat.face().is_some());
}

// volume-caps.test.ts
//
// The trunk has ends. Measured as a radius per height band, its signed
// clearance used to stop at the top and bottom: a point well inside the ribs a
// hair below the shoulders read as deeply buried, and the same point a hair
// above as absent.
#[test]
fn the_torso_caps_close_the_clearance_to_contact() {
    for top in [true, false] {
        let mut s = subject(0.0, 1.0);
        let frame = captured(&s.volumes);
        let pose = frame.torso.unwrap();
        let torso = s.volumes.torso.clone().unwrap();
        let sign = if top { 1.0 } else { -1.0 };
        let cap = if top { torso.top } else { torso.bottom };
        let span = torso.top - torso.bottom;
        let mut previous = f64::NEG_INFINITY;
        for inset in [span * 0.02, span * 0.01, span * 0.001, 0.0] {
            // A point at half the radius in front of the axis, `inset` inside the cap.
            let h = cap - sign * inset;
            let r = surface_of(&torso, h, PI / 2.0, None);
            let p = at(&pose.o, &[(&pose.up, h), (&pose.fwd, r * 0.5)]);
            let mut rows = make_clearances();
            s.volumes.sample_volume_clearances(&frame, &p, &mut rows);
            let row = rows[0];
            assert!(row.valid);
            close(row.distance, -inset, 12);
            close(row.normal.dot(&pose.up), sign, 12);
            assert!(row.distance > previous);
            previous = row.distance;
        }
    }
}

#[test]
fn returns_the_full_height_and_bearing_clearance_gradient() {
    for (yaw, scale) in [(0.0, 1.0), (0.7, 1.3)] {
        let mut s = subject(yaw, scale);
        let snapshot = captured(&s.volumes);
        let pose = snapshot.torso.unwrap();
        let volume = s.volumes.torso.as_mut().unwrap();
        volume.bands = 3.0;
        volume.sectors = 4.0;
        let radius = volume.radius;
        volume.r = Some(
            (0..12)
                .map(|i| (radius * (1.0 + 0.1 * f64::from(i / 4) + 0.05 * f64::from(i % 4))) as f32)
                .collect(),
        );
        let volume = volume.clone();
        let height = volume.bottom + (volume.top - volume.bottom) * ((0.35 + 0.5) / volume.bands);
        let theta = ((1.25 + 0.5) / volume.sectors) * PI * 2.0;
        let mut radial = pose.right;
        radial
            .multiply_scalar(theta.cos())
            .add_scaled_vector(&pose.fwd, theta.sin());
        let point = at(
            &pose.o,
            &[
                (&pose.up, height),
                (&radial, surface_of(&volume, height, theta, None) * 0.8),
            ],
        );
        let mut read = |p: &Vec3| {
            let mut rows = make_clearances();
            s.volumes.sample_volume_clearances(&snapshot, p, &mut rows);
            rows[0]
        };
        let result = read(&point);
        let step = CBRT_EPSILON * (volume.top - volume.bottom);
        let mut numerical = Vec3::default();
        for axis in 0..3 {
            let (mut plus, mut minus) = (point, point);
            *component(&mut plus, axis) += step;
            *component(&mut minus, axis) -= step;
            *component(&mut numerical, axis) =
                (read(&plus).distance - read(&minus).distance) / (2.0 * step);
        }
        assert!(result.valid);
        assert!(result.distance < 0.0);
        assert!(result.normal.distance_to(&numerical) < 1e-8);
        assert!(result.normal.dot(&pose.up) < 0.0);
        close(result.normal.dot(&radial), 1.0, 10);
        assert!(result.normal.length() > 1.0);
    }
}

#[test]
fn uses_the_measured_head_caps_to_leave_the_volume_vertically() {
    for top in [true, false] {
        let mut s = subject(0.7, 1.3);
        let snapshot = captured(&s.volumes);
        let pose = snapshot.head.unwrap();
        let volume = s.volumes.head.as_ref().unwrap().vol.clone();
        let mut outward = pose.up;
        outward.multiply_scalar(if top { 1.0 } else { -1.0 });
        let height = if top { volume.top } else { volume.bottom };
        let boundary = at(
            &pose.o,
            &[
                (&pose.up, height),
                (&pose.fwd, surface_of(&volume, height, PI / 2.0, None) * 0.2),
            ],
        );
        let step = CBRT_EPSILON * (volume.top - volume.bottom);
        let inside = at(&boundary, &[(&outward, -step)]);
        let mut read = |p: &Vec3| {
            let mut rows = make_clearances();
            s.volumes.sample_volume_clearances(&snapshot, p, &mut rows);
            rows[1]
        };
        let contact = read(&boundary);
        let buried = read(&inside);
        assert!(contact.valid);
        close(contact.distance, 0.0, 12);
        assert!(contact.normal.distance_to(&outward) < 1e-12);
        assert!(buried.valid);
        close(buried.distance, -step, 12);
        assert!(buried.normal.distance_to(&outward) < 1e-12);
        let restored = at(&inside, &[(&buried.normal, -buried.distance)]);
        close(read(&restored).distance, 0.0, 12);
    }
}

#[test]
fn agrees_with_the_arm_proxy_loops() {
    // The scaled variant is left out: the recorded tables and lengths were measured at
    // scale 1, so scaling the bones alone would not be the avatar TS scales.
    for (yaw, scale) in [(0.0, 1.0), (0.7, 1.0)] {
        let mut s = subject(yaw, scale);
        let mut snapshot = make_body_volume_frame();
        s.b.anat.capture_volume_frame(&mut snapshot);
        let (sh, la, lf, _) = arm_of(&mut s.b.graph, &s.b.profile, Side::L);
        let lh = s.b.profile.limb[0].tip[2].unwrap() * HAND_CONTACT;
        let (right, up) = (*s.b.anat.right(), *s.b.anat.up());
        let mut across = right;
        across.add_scaled_vector(&up, -0.3).normalize();
        let mut down = up;
        down.negate();
        let (mut saw_contact, mut saw_clear) = (false, false);
        for d in [across, down] {
            // proxyPoints: the upper arm from TORSO_ARM_START, then the forearm and hand.
            let mut points = Vec::new();
            let span = la * (1.0 - TORSO_ARM_START);
            for i in 0..=TORSO_SAMPLES {
                let along = la * TORSO_ARM_START + (span * i as f64) / TORSO_SAMPLES as f64;
                points.push(at(&sh, &[(&d, along)]));
            }
            let e = at(&sh, &[(&d, la)]);
            for i in 1..=TORSO_SAMPLES {
                points.push(at(&e, &[(&d, (lf * i as f64) / TORSO_SAMPLES as f64)]));
            }
            let w = at(&e, &[(&d, lf)]);
            for i in 1..=TORSO_SAMPLES {
                points.push(at(&w, &[(&d, (lh * i as f64) / TORSO_SAMPLES as f64)]));
            }
            assert_eq!(points.len(), 3 * TORSO_SAMPLES + 1);
            s.b.anat.set_arm(&sh, la, lf, lh);
            s.b.anat.measure(Side::L, &d, &d, &d, None, 0.0, 0.0);
            let legacy_contact = s.b.anat.m.torso > 0.0;
            let mut signed_contact = false;
            for p in &points {
                let mut rows = make_clearances();
                s.b.anat.sample_volume_clearances(&snapshot, p, &mut rows);
                for (k, entry) in rows.iter().enumerate() {
                    if !entry.valid {
                        continue;
                    }
                    signed_contact |= entry.distance < 0.0;
                    let pose = if k == 0 {
                        snapshot.torso
                    } else {
                        snapshot.head
                    }
                    .unwrap();
                    let vol = if k == 0 {
                        s.volumes.torso.clone().unwrap()
                    } else {
                        s.volumes.head.as_ref().unwrap().vol.clone()
                    };
                    let mut rel = *p;
                    rel.sub(&pose.o);
                    let height = rel.dot(&pose.up);
                    let mut radial = rel;
                    radial.add_scaled_vector(&pose.up, -height);
                    let n = entry.normal;
                    assert!(n.x.is_finite() && n.y.is_finite() && n.z.is_finite());
                    let (top, bottom) = (height - vol.top, vol.bottom - height);
                    if entry.distance == js_max(top, bottom) {
                        close(n.dot(&pose.up), if top >= bottom { 1.0 } else { -1.0 }, 10);
                    } else {
                        // A radial surface's gradient has unit radial component, but its
                        // height and bearing components must retain their magnitude.
                        close(n.dot(radial.normalize()), 1.0, 10);
                    }
                }
            }
            assert_eq!(signed_contact, legacy_contact);
            saw_contact |= legacy_contact;
            saw_clear |= !legacy_contact;
        }
        assert!(saw_contact && saw_clear);
    }
}

#[test]
fn keeps_the_one_percent_torso_contact_boundary_on_both_sides() {
    let mut b = body();
    let mut snapshot = make_body_volume_frame();
    b.anat.capture_volume_frame(&mut snapshot);
    let pose = snapshot.torso.unwrap();
    let torso = b.anat.body().torso.clone().unwrap();
    let h = (torso.top + torso.bottom) * 0.5;
    let r = surface_of(&torso, h, 0.0, None);
    let radial = pose.right;
    let mut at_depth = |depth: f64| {
        let p = at(&pose.o, &[(&pose.up, h), (&radial, r * (1.0 - depth))]);
        let mut rows = make_clearances();
        b.anat.sample_volume_clearances(&snapshot, &p, &mut rows);
        assert!(rows[0].valid);
        b.anat.set_arm(&at(&p, &[(&radial, -1e-8)]), 1e-8, 0.0, 0.0);
        b.anat
            .measure(Side::L, &radial, &radial, &radial, None, 0.0, 0.0);
        (rows[0].distance, b.anat.m.torso)
    };
    let inside = at_depth(0.0101);
    let outside = at_depth(0.0099);
    assert!(inside.0 < 0.0);
    assert!(inside.1 > 0.0);
    assert!(outside.0 > 0.0);
    assert_eq!(outside.1, 0.0);
    close(at_depth(0.01).0, 0.0, 7);
}

#[test]
fn uses_the_captured_frames_after_live_bones_move() {
    let mut s = subject(0.4, 1.1);
    let mut snapshot = make_body_volume_frame();
    s.b.anat.capture_volume_frame(&mut snapshot);
    let old = snapshot;
    let head_pose = snapshot.head.unwrap();
    let head_point = at(
        &head_pose.o,
        &[(&head_pose.up, 0.015), (&head_pose.fwd, 0.12)],
    );
    let input_before = head_point;
    let read = |anat: &mut ArmAnatomy, frame: &BodyVolumeFrame, p: &Vec3| {
        let mut rows = make_clearances();
        anat.sample_volume_clearances(frame, p, &mut rows);
        rows
    };
    let before = read(&mut s.b.anat, &snapshot, &head_point);
    assert!(before[1].valid);
    let torso_pose = snapshot.torso.unwrap();
    let torso = s.volumes.torso.clone().unwrap();
    let torso_point = at(
        &torso_pose.o,
        &[
            (&torso_pose.up, (torso.top + torso.bottom) * 0.5),
            (&torso_pose.right, 0.02),
        ],
    );
    let torso_before = read(&mut s.b.anat, &snapshot, &torso_point);
    assert!(torso_before[0].valid);

    let chest = s.b.chest() as usize;
    let head = s.b.profile.bone(BoneSlot::Head).unwrap() as usize;
    s.b.graph.position[3 * chest] += 0.08;
    s.b.graph.position[3 * head + 2] += 0.1;
    s.b.graph.update_matrix_world(0, true);
    assert!(s.b.anat.update(&mut s.b.graph));

    assert_eq!(read(&mut s.b.anat, &snapshot, &head_point), before);
    assert_eq!(read(&mut s.b.anat, &snapshot, &torso_point), torso_before);
    assert_eq!(head_point, input_before);
    assert_eq!(snapshot, old);

    let mut next = make_body_volume_frame();
    s.b.anat.capture_volume_frame(&mut next);
    assert!(next.head.unwrap().o.distance_to(&head_pose.o) > 0.05);
    assert_ne!(
        read(&mut s.b.anat, &next, &head_point)[1].distance,
        before[1].distance
    );
    assert!(next.torso.unwrap().o.distance_to(&torso_pose.o) > 0.05);
    assert_ne!(
        read(&mut s.b.anat, &next, &torso_point)[0].distance,
        torso_before[0].distance
    );
}

#[test]
fn uses_finite_normals_on_the_axis_and_neutral_rows_outside() {
    let mut b = body();
    let mut snapshot = make_body_volume_frame();
    b.anat.capture_volume_frame(&mut snapshot);
    let head_pose = snapshot.head.unwrap();
    let head_volume = b.anat.body().head.as_ref().unwrap().vol.clone();
    let axial = at(&head_pose.o, &[(&head_pose.up, 0.01)]);
    let mut rows = make_clearances();
    b.anat
        .sample_volume_clearances(&snapshot, &axial, &mut rows);
    let head = rows[1];
    assert!(head.valid);
    assert!(head.distance.is_finite());
    assert!(head.normal.x.is_finite() && head.normal.y.is_finite() && head.normal.z.is_finite());
    assert!(head.normal.dot(&head_pose.fwd) > 0.999999);
    assert_eq!(rows.map(|r| r.surface), [Surface::Torso, Surface::Head]);

    let outside = at(
        &head_pose.o,
        &[
            (&head_pose.up, head_volume.top + 0.1),
            (&head_pose.fwd, 0.1),
        ],
    );
    let mut out = make_clearances();
    out[1].valid = true;
    out[1].distance = 23.0;
    out[1].normal.set(1.0, 2.0, 3.0);
    b.anat
        .sample_volume_clearances(&snapshot, &outside, &mut out);
    assert!(!out[1].valid);
    assert_eq!(out[1].distance, f64::INFINITY);
    assert_eq!(out[1].normal, Vec3::default());

    let torso_pose = snapshot.torso.unwrap();
    let torso = b.anat.body().torso.clone().unwrap();
    let outside_torso = at(
        &torso_pose.o,
        &[(&torso_pose.up, torso.top + 0.1), (&torso_pose.fwd, 0.1)],
    );
    b.anat
        .sample_volume_clearances(&snapshot, &outside_torso, &mut out);
    assert!(!out[0].valid);
    assert_eq!(out[0].distance, f64::INFINITY);
    assert_eq!(out[0].normal, Vec3::default());
}

#[test]
fn marks_a_missing_torso_or_head_invalid_without_stale_output() {
    // A root with no skin: neither the head volume nor the face was measured.
    let (graph, mut profile) = graph_and_profile(0.0, 1.0);
    profile.measured.head = None;
    profile.measured.face = None;
    let mut b = body_of(graph, profile);
    let mut frame = make_body_volume_frame();
    b.anat.capture_volume_frame(&mut frame);
    assert!(frame.head.is_none());
    assert!(b.anat.face().is_none());
    let mut out = make_clearances();
    out[1].valid = true;
    out[1].distance = 12.0;
    out[1].normal.set(2.0, 3.0, 4.0);
    b.anat
        .sample_volume_clearances(&frame, &Vec3::default(), &mut out);
    assert!(!out[1].valid);
    assert_eq!(out[1].distance, f64::INFINITY);
    assert_eq!(out[1].normal, Vec3::default());

    // No shoulders, so no trunk to measure.
    let (graph, mut profile) = graph_and_profile(0.0, 1.0);
    for slot in [
        BoneSlot::UpperArmL,
        BoneSlot::UpperArmR,
        BoneSlot::ShoulderL,
        BoneSlot::ShoulderR,
    ] {
        profile.bones[slot as usize] = crate::profile::NO_NODE;
    }
    let mut b = body_of(graph, profile);
    let mut frame = make_body_volume_frame();
    b.anat.capture_volume_frame(&mut frame);
    assert!(frame.torso.is_none());
    let mut out = make_clearances();
    out[0].valid = true;
    out[0].distance = 45.0;
    out[0].normal.set(4.0, 5.0, 6.0);
    b.anat
        .sample_volume_clearances(&frame, &Vec3::default(), &mut out);
    assert!(!out[0].valid);
    assert_eq!(out[0].distance, f64::INFINITY);
    assert_eq!(out[0].normal, Vec3::default());
    // And the arm queries that need a trunk decline.
    let mut u = Vec3::new(0.0, -1.0, 0.0);
    b.anat.set_arm(&Vec3::default(), 0.2, 0.2, 0.05);
    assert!(!b.anat.clear_hand(Side::L, &mut u, None, None));
    assert_eq!(
        b.anat.measure(Side::L, &u, &u, &u, None, 0.0, 0.0).torso,
        0.0
    );
}

#[test]
fn surface_moves_a_buried_point_out_along_its_radius() {
    let mut b = body();
    let o = *b.anat.axis_o();
    let (up, right) = (*b.anat.up(), *b.anat.right());
    let torso = b.anat.body().torso.clone().unwrap();
    let h = (torso.top + torso.bottom) * 0.5;
    let mut p = at(
        &o,
        &[(&up, h), (&right, 0.5 * surface_of(&torso, h, 0.0, None))],
    );
    let before = p;
    let depth = b.anat.surface(&mut p);
    assert!(depth > 0.4 && depth < 0.6);
    // Out to the surface, along the radius: the height is kept.
    let mut moved = p;
    moved.sub(&before);
    assert!(moved.dot(&up).abs() < 1e-12);
    let mut again = p;
    assert!(b.anat.surface(&mut again) <= 1e-9);
    // A clear point stays where it is.
    let mut clear = at(&o, &[(&right, 1.0)]);
    let copy = clear;
    assert_eq!(b.anat.surface(&mut clear), 0.0);
    assert_eq!(clear, copy);
}
