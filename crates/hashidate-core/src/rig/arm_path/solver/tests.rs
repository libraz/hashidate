use super::*;

/// What the TS tests observe by spying on the solver's private methods, recorded where those
/// methods run.
#[derive(Default)]
pub(super) struct Trace {
    /// The TS `output.iterations` while a call runs: 0 outside the plan loop.
    pub iteration: usize,
    pub certificates: Vec<Certificate>,
    pub retractions: Vec<Retraction>,
    pub qp_calls: [usize; MAX_ITERATIONS + 1],
    pub candidates: [usize; MAX_ITERATIONS + 1],
    pub pole_probes: Vec<(f64, f64)>,
    pub accepted_lines: [usize; MAX_LINE_SEARCHES],
    pub push_clears: usize,
    pub row_layouts: usize,
    pub qp_results: [usize; 3],
    pub temporal_steps: usize,
    pub gauge_moves: usize,
}

/// A `certifyCurrent` that had work to do.
#[derive(Clone, Debug)]
pub(super) struct Certificate {
    pub attempted: [f64; DOFS],
    pub checkpoint: [f64; DOFS],
    pub returned: [f64; DOFS],
    pub certified: bool,
    pub settled: bool,
    pub iteration: usize,
}

impl Certificate {
    pub fn before(solver: &ArmStepSolver) -> Certificate {
        Certificate {
            attempted: solver.states[CURRENT].q,
            checkpoint: solver.states[CERTIFIED_CHECKPOINT].q,
            returned: [0.0; DOFS],
            certified: false,
            settled: solver.is_settled(CURRENT),
            iteration: solver.trace.iteration,
        }
    }

    pub fn after(mut self, solver: &mut ArmStepSolver, certified: bool) {
        self.returned = solver.states[CURRENT].q;
        self.certified = certified;
        solver.trace.certificates.push(self);
    }
}

/// A `retractElbow`, measured against its primary state as `observeHierarchy` does.
#[derive(Clone, Copy, Debug)]
pub(super) struct Retraction {
    pub accepted: bool,
    pub primary_change: f64,
    pub elbow_improvement: f64,
    pub wrist_movement: f64,
    pub hand_movement: f64,
    pub palm_movement: f64,
}

impl Trace {
    pub fn note_retraction(
        &mut self,
        states: &[PathState],
        primary: usize,
        candidate: usize,
        accepted: bool,
    ) {
        let (p, c) = (&states[primary], &states[candidate]);
        self.retractions.push(Retraction {
            accepted,
            primary_change: c.primary_error - p.primary_error,
            elbow_improvement: p.secondary_error - c.secondary_error,
            wrist_movement: c.forward.wrist.distance_to(&p.forward.wrist),
            hand_movement: c.forward.h.distance_to(&p.forward.h),
            palm_movement: c.forward.palm.distance_to(&p.forward.palm),
        });
    }
}

// --- the recorded battery ------------------------------------------------------------------

use super::super::plan::make_arm_path_plan_output;
use crate::anatomy::joints::JointTable;
use crate::corpus_replay::Corpus;
use crate::math::Quat;
use crate::profile::{Finger, Side};
use crate::rig::arm_configuration::{BoneCalibration, HandCalibration, UpperCalibration};
use crate::rig::hand_geometry::{FingerJointPath, FingerPointPath};
use crate::rig::hands::FingerSpec;
use crate::rig::testkit::fnv_f64s;
use std::collections::HashMap;

/// A slot's recorded key and point.
type Layout = (Option<ClearanceKey>, Option<usize>);

/// A battery file's stream, read front to back.
struct Stream<'a> {
    values: &'a [f64],
    at: usize,
}

impl<'a> Stream<'a> {
    fn done(&self) -> bool {
        self.at == self.values.len()
    }

    fn f64(&mut self) -> f64 {
        let v = self.values[self.at];
        self.at += 1;
        v
    }

    fn take(&mut self, n: usize) -> &'a [f64] {
        let v = &self.values[self.at..self.at + n];
        self.at += n;
        v
    }

    fn index(&mut self) -> usize {
        let v = self.f64();
        assert!(v >= 0.0 && v.fract() == 0.0, "{v} is not an index");
        v as usize
    }

    /// A TS index that may be `-1` for none.
    fn index_or_none(&mut self) -> Option<usize> {
        let v = self.f64();
        (v >= 0.0).then_some(v as usize)
    }

    fn flag(&mut self) -> bool {
        self.f64() == 1.0
    }

    fn vec3(&mut self) -> Vec3 {
        let v = self.take(3);
        Vec3::new(v[0], v[1], v[2])
    }

    fn quat(&mut self) -> Quat {
        let v = self.take(4);
        Quat::new(v[0], v[1], v[2], v[3])
    }

    fn q(&mut self) -> [f64; DOFS] {
        self.take(DOFS).try_into().expect("seven values")
    }

    fn opt_f64(&mut self) -> Option<f64> {
        self.flag().then(|| self.f64())
    }

    fn opt_vec3(&mut self) -> Option<Vec3> {
        self.flag().then(|| self.vec3())
    }

    fn spec(&mut self) -> FingerSpec {
        std::array::from_fn(|_| self.opt_f64())
    }
}

/// A solver definition: what it was built from.
struct Definition {
    geometry: HandGeometryCalibration,
    solver: ArmStepSolver,
}

fn definition(s: &mut Stream) -> Definition {
    let hand_length = s.f64();
    let resolution = s.f64();
    let calibration = ArmCalibration {
        upper: UpperCalibration {
            axis: s.vec3(),
            rest: s.quat(),
            front: s.vec3(),
        },
        lower: BoneCalibration {
            axis: s.vec3(),
            rest: s.quat(),
        },
        hand: HandCalibration {
            axis: s.vec3(),
            rest: s.quat(),
            palm: s.vec3(),
        },
        radial_sign: s.f64(),
        joints: JointTable::human(),
    };
    let hand_present = s.opt_f64().map(|v| v == 1.0);
    let metric_scale = s.f64();
    let n = s.index();
    let points = (0..n)
        .map(|_| {
            let finger = Finger::ALL[s.index()];
            let joint_index = s.index();
            let tip = s.flag();
            let nodes = s.flag().then(|| {
                let count = s.index();
                (0..count)
                    .map(|_| FingerJointPath {
                        position: s.vec3(),
                        rest: s.quat(),
                        scale: s.vec3(),
                        curl_axis: s.opt_vec3(),
                        splay_axis: s.opt_vec3(),
                        joint_index: s.opt_f64().map(|v| v as usize),
                    })
                    .collect()
            });
            FingerPointPath {
                finger,
                joint_index,
                tip,
                nodes,
                previous_point: s.opt_f64().map(|v| v as usize),
                last_point: s.opt_f64().map(|v| v as usize),
            }
        })
        .collect();
    let geometry = HandGeometryCalibration {
        hand_present,
        metric_scale,
        joints: JointTable::human(),
        points,
    };
    let solver = ArmStepSolver::new(&calibration, &geometry, hand_length, resolution);
    Definition { geometry, solver }
}

/// One recorded row: its slot, and its key and point when they changed.
struct Entry {
    slot: usize,
    layout: Option<Layout>,
    valid: bool,
    distance: f64,
    normal: Vec3,
}

struct Sample {
    hash: [f64; 2],
    entries: Vec<Entry>,
}

fn sample(s: &mut Stream) -> Sample {
    let hash = [s.f64(), s.f64()];
    let n = s.index();
    let entries = (0..n)
        .map(|_| {
            let tag = s.f64();
            let (slot, layout) = if tag < 0.0 {
                let slot = (-tag) as usize - 1;
                let key = s.index_or_none().map(|k| k as ClearanceKey);
                (slot, Some((key, s.index_or_none())))
            } else {
                (tag as usize, None)
            };
            Entry {
                slot,
                layout,
                valid: s.flag(),
                distance: s.f64(),
                normal: s.vec3(),
            }
        })
        .collect();
    Sample { hash, entries }
}

fn halves(h: u64) -> [f64; 2] {
    [(h >> 32) as f64, (h & 0xffff_ffff) as f64]
}

fn points_hash(points: &[ArmPathPoint]) -> [f64; 2] {
    let flat: Vec<f64> = points
        .iter()
        .flat_map(|p| [p.position.x, p.position.y, p.position.z])
        .collect();
    halves(fnv_f64s(&flat))
}

fn rows_hash(rows: &[ArmPathClearance]) -> [f64; 2] {
    let flat: Vec<f64> = rows
        .iter()
        .flat_map(|r| {
            [
                r.key.map_or(-1.0, f64::from),
                r.point_index.map_or(-1.0, |p| p as f64),
                f64::from(u8::from(r.valid)),
                r.distance,
                r.normal.x,
                r.normal.y,
                r.normal.z,
            ]
        })
        .collect();
    halves(fnv_f64s(&flat))
}

/// Answers each `sample` with the next recorded one, after checking it asks about the same
/// points bit for bit.
struct Recorded<'a> {
    rows: usize,
    samples: Vec<Sample>,
    next: usize,
    layout: &'a mut Vec<Layout>,
    at: String,
}

impl ArmPathEnvironment for Recorded<'_> {
    fn row_count(&self) -> usize {
        self.rows
    }

    fn sample(&mut self, points: &[ArmPathPoint], out: &mut [ArmPathClearance]) {
        let at = format!("{} sample {}", self.at, self.next);
        let recorded = self
            .samples
            .get(self.next)
            .unwrap_or_else(|| panic!("{at}: the TS made no such sample"));
        self.next += 1;
        assert_eq!(points_hash(points), recorded.hash, "{at}: points");
        if self.layout.len() != out.len() {
            *self.layout = vec![(None, None); out.len()];
        }
        for (slot, row) in out.iter_mut().enumerate() {
            *row = ArmPathClearance {
                key: self.layout[slot].0,
                point_index: self.layout[slot].1,
                ..ArmPathClearance::default()
            };
        }
        for e in &recorded.entries {
            if let Some(layout) = e.layout {
                self.layout[e.slot] = layout;
                out[e.slot].key = layout.0;
                out[e.slot].point_index = layout.1;
            }
            out[e.slot].valid = e.valid;
            out[e.slot].distance = e.distance;
            out[e.slot].normal = e.normal;
        }
    }
}

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

fn forward_values(r: &ArmForwardResult) -> Vec<f64> {
    let mut out = Vec::with_capacity(42);
    for v in [r.u, r.l, r.h, r.palm, r.elbow, r.wrist] {
        out.extend([v.x, v.y, v.z]);
    }
    for q in [
        r.upper_world,
        r.lower_world,
        r.hand_world,
        r.upper_local,
        r.lower_local,
        r.hand_local,
    ] {
        out.extend([q.x, q.y, q.z, q.w]);
    }
    out
}

/// What one battery file exercised, summed over its calls and its solvers.
#[derive(Default, Debug)]
struct Coverage {
    plans: usize,
    restores: usize,
    statuses: [usize; 4],
    refused: usize,
    samples: usize,
    elbow: usize,
    no_elbow: usize,
    no_palm: usize,
    row_counts: Vec<usize>,
    push_clears: usize,
    row_layouts: usize,
    failed_certificates: usize,
    certificates: usize,
    accepted_retractions: usize,
    halvings: usize,
    gauge_moves: usize,
    temporal_steps: usize,
    qp_results: [usize; 3],
}

impl Coverage {
    fn add(&mut self, other: &Coverage) {
        self.plans += other.plans;
        self.restores += other.restores;
        for i in 0..4 {
            self.statuses[i] += other.statuses[i];
        }
        self.refused += other.refused;
        self.samples += other.samples;
        self.elbow += other.elbow;
        self.no_elbow += other.no_elbow;
        self.no_palm += other.no_palm;
        for &r in &other.row_counts {
            if !self.row_counts.contains(&r) {
                self.row_counts.push(r);
            }
        }
        self.push_clears += other.push_clears;
        self.row_layouts += other.row_layouts;
        self.failed_certificates += other.failed_certificates;
        self.certificates += other.certificates;
        self.accepted_retractions += other.accepted_retractions;
        self.halvings += other.halvings;
        self.gauge_moves += other.gauge_moves;
        self.temporal_steps += other.temporal_steps;
        for i in 0..3 {
            self.qp_results[i] += other.qp_results[i];
        }
    }
}

/// Replay one battery file on one Rust solver per recorded definition, in recorded order.
fn replay(name: &str) -> Coverage {
    let corpus = Corpus::load(name);
    let case = corpus.case(0);
    let mut s = Stream {
        values: case.output("stream"),
        at: 0,
    };
    let mut records = 0;
    let mut definitions: Vec<Definition> = Vec::new();
    let mut layouts: HashMap<usize, Vec<Layout>> = HashMap::new();
    let mut coverage = Coverage::default();
    let mut call = 0;
    while !s.done() {
        records += 1;
        let tag = s.index();
        if tag == 0 {
            let id = s.index();
            assert_eq!(id, definitions.len(), "{name}: definitions in order");
            definitions.push(definition(&mut s));
            continue;
        }
        let at = format!("{name} call {call}");
        let def = s.index();
        let request = ArmPathRequest {
            wrist: s.vec3(),
            hand: s.vec3(),
            palm: s.opt_vec3(),
            curls: s.spec(),
            spread: s.spec(),
            elbow: s.opt_vec3(),
        };
        let start = s.q();
        let context = ArmForwardContext {
            side: Side::BOTH[s.index()],
            shoulder: s.vec3(),
            upper_length: s.f64(),
            lower_length: s.f64(),
            up: s.vec3(),
            right: s.vec3(),
            forward: s.vec3(),
            upper_parent_world: s.quat(),
        };
        let bounds = ArmPathBounds {
            lower: s.q(),
            upper: s.q(),
        };
        let rows = s.index();
        let output_rows = s.index();
        let n = s.index();
        let samples: Vec<Sample> = (0..n).map(|_| sample(&mut s)).collect();
        let d = &mut definitions[def];
        let mut out = make_arm_path_plan_output(&d.geometry, output_rows);
        let mut environment = Recorded {
            rows,
            samples,
            next: 0,
            layout: layouts.entry(def).or_default(),
            at: at.clone(),
        };
        let returned = if tag == 1 {
            d.solver.plan(
                &request,
                &start,
                &context,
                &bounds,
                &mut environment,
                &mut out,
            );
            true
        } else {
            d.solver.restore_endpoint(
                &request,
                &start,
                &context,
                &bounds,
                &mut environment,
                &mut out,
            )
        };
        assert_eq!(environment.next, n, "{at}: samples taken");
        assert_eq!(returned, s.flag(), "{at}: returned");
        assert_eq!(bits(&out.q), bits(&s.q()), "{at}: q");
        let c = &out.configuration;
        let conf = [
            c.shoulder_plane,
            c.shoulder_lift,
            c.humeral_rotation,
            c.elbow_flex,
            c.forearm_roll,
            c.wrist_flex,
            c.wrist_dev,
        ];
        assert_eq!(bits(&conf), bits(&s.q()), "{at}: configuration");
        assert_eq!(
            bits(&forward_values(&out.forward)),
            bits(s.take(42)),
            "{at}: forward"
        );
        assert_eq!(out.status as usize, s.index(), "{at}: status");
        for (v, k) in [
            (out.position_error, "positionError"),
            (out.orientation_error, "orientationError"),
            (out.secondary_error, "secondaryError"),
            (out.max_violation, "maxViolation"),
        ] {
            assert_eq!(v.to_bits(), s.f64().to_bits(), "{at}: {k}");
        }
        assert_eq!(out.iterations, s.index(), "{at}: iterations");
        assert_eq!(out.environment_batches, s.index(), "{at}: batches");
        assert_eq!(points_hash(&out.points), [s.f64(), s.f64()], "{at}: points");
        assert_eq!(rows_hash(&out.clearances), [s.f64(), s.f64()], "{at}: rows");

        if tag == 1 {
            coverage.plans += 1;
            coverage.statuses[out.status as usize] += 1;
        } else {
            coverage.restores += 1;
            coverage.refused += usize::from(!returned);
        }
        coverage.samples += n;
        if request.elbow.is_some() {
            coverage.elbow += 1;
        } else {
            coverage.no_elbow += 1;
        }
        coverage.no_palm += usize::from(request.palm.is_none());
        if !coverage.row_counts.contains(&rows) {
            coverage.row_counts.push(rows);
        }
        call += 1;
    }
    assert_eq!(
        records as f64,
        case.scalar("records", false),
        "{name}: records"
    );
    for d in &definitions {
        let t = &d.solver.trace;
        coverage.push_clears += t.push_clears;
        coverage.row_layouts += t.row_layouts;
        coverage.certificates += t.certificates.len();
        coverage.failed_certificates += t.certificates.iter().filter(|c| !c.certified).count();
        coverage.accepted_retractions += t.retractions.iter().filter(|r| r.accepted).count();
        coverage.halvings += t.accepted_lines[1..].iter().sum::<usize>();
        coverage.gauge_moves += t.gauge_moves;
        coverage.temporal_steps += t.temporal_steps;
        for i in 0..3 {
            coverage.qp_results[i] += t.qp_results[i];
        }
    }
    coverage
}

const BATTERY: [&str; 5] = [
    "arm-path-solver-battery-a",
    "arm-path-solver-battery-b",
    "arm-path-solver-battery-c",
    "arm-path-solver-battery-d",
    "arm-path-solver-battery-e",
];

/// `tests/corpora/arm-path-solver-battery-*`: every recorded call, with every sample the TS
/// made, replayed bit for bit on one solver per definition; see the recorder's file comment.
#[test]
fn replays_the_solver_battery_bit_for_bit() {
    let mut total = Coverage::default();
    for name in BATTERY {
        let coverage = replay(name);
        eprintln!("{name}: {coverage:?}");
        total.add(&coverage);
    }
    eprintln!("battery: {total:?}");
    let c = &total;
    // Every status, and both answers of a restore.
    assert!(c.statuses.iter().all(|&n| n > 0), "{:?}", c.statuses);
    assert!(c.refused > 0 && c.restores > c.refused);
    // Elbow and palm requests both ways, several row counts on one solver.
    assert!(c.elbow > 0 && c.no_elbow > 0 && c.no_palm > 0);
    assert!(c.row_counts.len() > 3 && c.row_layouts > c.row_counts.len());
    // The steps a plan can take.
    for (n, what) in [
        (c.push_clears, "push clear"),
        (c.failed_certificates, "failed certificate"),
        (c.accepted_retractions, "accepted retraction"),
        (c.halvings, "accepted halving"),
        (c.gauge_moves, "gauge move"),
        (c.temporal_steps, "temporal step"),
        (c.qp_results[QpResult::Infeasible as usize], "infeasible QP"),
    ] {
        assert!(n > 0, "the battery has no {what}");
    }
}

// --- the properties of `tests/rig/arm-path.test.ts` ---------------------------------------

use crate::math::f::{CBRT_EPSILON, EPSILON_2_3};
use crate::profile::{ArmSlot, BoneSlot};
use crate::rig::arm_configuration::{
    ArmCalibrationInput, ArmConfiguration, BoneCalibrationInput, HandCalibrationInput,
    UpperCalibrationInput, capture_arm_calibration,
};
use crate::rig::finger_axes::solve_finger_axes;
use crate::rig::hand_geometry::capture_hand_geometry;
use crate::rig::hands::EMPTY_SPEC;
use crate::rig::testkit::{avatar, bone, rest_of, rest_table};
use std::panic::{AssertUnwindSafe, catch_unwind};

const HAND_PROXY: usize = TORSO_SAMPLES * 2 + 1;
const UP: Vec3 = Vec3::new(0.0, 1.0, 0.0);
const RIGHT: Vec3 = Vec3::new(1.0, 0.0, 0.0);
const FORWARD: Vec3 = Vec3::new(0.0, 0.0, 1.0);

/// An environment of `rows` rows filled by `fill`, given the 1-based sample count.
struct Env<F> {
    rows: usize,
    calls: usize,
    fill: F,
}

impl<F: FnMut(usize, &[ArmPathPoint], &mut [ArmPathClearance])> ArmPathEnvironment for Env<F> {
    fn row_count(&self) -> usize {
        self.rows
    }

    fn sample(&mut self, points: &[ArmPathPoint], out: &mut [ArmPathClearance]) {
        self.calls += 1;
        (self.fill)(self.calls, points, out);
    }
}

fn env<F: FnMut(usize, &[ArmPathPoint], &mut [ArmPathClearance])>(rows: usize, fill: F) -> Env<F> {
    Env {
        rows,
        calls: 0,
        fill,
    }
}

fn free() -> Env<impl FnMut(usize, &[ArmPathPoint], &mut [ArmPathClearance])> {
    env(0, |_, _, _| {})
}

fn set_row(
    row: &mut ArmPathClearance,
    key: u32,
    point: usize,
    valid: bool,
    distance: f64,
    normal: Vec3,
) {
    *row = ArmPathClearance {
        key: Some(key),
        point_index: Some(point),
        valid,
        distance,
        normal,
    };
}

/// One valid row on `point`, with `field` giving its distance and normal at the point.
fn row_env(
    key: u32,
    point: usize,
    mut field: impl FnMut(&Vec3) -> (f64, Vec3),
) -> Env<impl FnMut(usize, &[ArmPathPoint], &mut [ArmPathClearance])> {
    env(1, move |_, points, rows| {
        let (d, n) = field(&points[point].position);
        set_row(&mut rows[0], key, point, true, d, n);
    })
}

/// The plane `offset - p·axis`, its normal `-axis`.
fn plane(
    point: usize,
    axis: Vec3,
    offset: f64,
) -> Env<impl FnMut(usize, &[ArmPathPoint], &mut [ArmPathClearance])> {
    row_env(0, point, move |p| (offset - p.dot(&axis), neg(axis)))
}

fn sphere(
    point: usize,
    center: Vec3,
    radius: f64,
) -> Env<impl FnMut(usize, &[ArmPathPoint], &mut [ArmPathClearance])> {
    row_env(0, point, move |p| sphere_row(p, &center, radius))
}

fn sphere_row(p: &Vec3, center: &Vec3, radius: f64) -> (f64, Vec3) {
    let mut n = sub(*p, *center);
    let d = n.length() - radius;
    if n.length_sq() < 1e-12 {
        n = UP;
    } else {
        n.normalize();
    }
    (d, n)
}

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    let mut v = Vec3::default();
    v.sub_vectors(&a, &b);
    v
}

fn neg(mut v: Vec3) -> Vec3 {
    *v.negate()
}

fn unit(mut v: Vec3) -> Vec3 {
    *v.normalize()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 5e-13
}

struct Fixture {
    calibration: ArmCalibration,
    context: ArmForwardContext,
    geometry: HandGeometryCalibration,
    hand_length: f64,
    solver: ArmStepSolver,
}

impl Fixture {
    fn new(side: Side, yaw: f64, scale: f64) -> Fixture {
        let identity = Quat::default();
        let joints = JointTable::human();
        let calibration = capture_arm_calibration(&ArmCalibrationInput {
            upper: UpperCalibrationInput {
                axis: UP,
                rest: identity,
                front: FORWARD,
            },
            lower: BoneCalibrationInput {
                axis: UP,
                rest: identity,
            },
            hand: HandCalibrationInput {
                axis: UP,
                rest: identity,
                palm: FORWARD,
            },
            radial_sign: if side == Side::L { -1.0 } else { 1.0 },
            joints: &joints,
        })
        .expect("the fixture calibrates");
        let mut rotation = Quat::default();
        rotation.set_from_axis_angle(&UP, yaw);
        let turn = |mut v: Vec3| *v.apply_quaternion(&rotation);
        let context = ArmForwardContext {
            side,
            shoulder: turn(Vec3::default()),
            upper_length: 0.31 * scale,
            lower_length: 0.27 * scale,
            up: turn(UP),
            right: turn(RIGHT),
            forward: turn(FORWARD),
            upper_parent_world: rotation,
        };
        // No finger chains is a valid captured hand shape for the numeric kernel.
        let geometry = HandGeometryCalibration {
            hand_present: None,
            metric_scale: scale,
            joints: JointTable::human(),
            points: Vec::new(),
        };
        Fixture::of(calibration, context, geometry, 0.1 * scale, 0.006 * scale)
    }

    fn of(
        calibration: ArmCalibration,
        context: ArmForwardContext,
        geometry: HandGeometryCalibration,
        hand_length: f64,
        resolution: f64,
    ) -> Fixture {
        let solver = ArmStepSolver::new(&calibration, &geometry, hand_length, resolution);
        Fixture {
            calibration,
            context,
            geometry,
            hand_length,
            solver,
        }
    }

    fn base() -> Fixture {
        Fixture::new(Side::R, 0.0, 1.0)
    }

    /// The base avatar's right hand in place of the empty one.
    fn fingers() -> Fixture {
        let h = Fixture::base();
        Fixture::of(
            h.calibration,
            h.context,
            finger_geometry(),
            h.hand_length,
            0.006,
        )
    }

    fn solver(&self, resolution: f64) -> ArmStepSolver {
        ArmStepSolver::new(
            &self.calibration,
            &self.geometry,
            self.hand_length,
            resolution,
        )
    }

    fn out(&self, rows: usize) -> ArmPathPlanOutput {
        make_arm_path_plan_output(&self.geometry, rows)
    }

    fn forward(&self, q: &[f64; DOFS]) -> ArmForwardResult {
        forward_of(&self.calibration, &self.context, q)
    }

    fn request_at(&self, q: &[f64; DOFS]) -> ArmPathRequest {
        let fk = self.forward(q);
        ArmPathRequest {
            wrist: fk.wrist,
            hand: fk.h,
            palm: Some(fk.palm),
            curls: EMPTY_SPEC,
            spread: EMPTY_SPEC,
            elbow: None,
        }
    }

    fn primary_error_at(&self, q: &[f64; DOFS], request: &ArmPathRequest) -> f64 {
        let r = self.forward(q);
        let hand = unit(request.hand);
        let l = self.hand_length;
        let at = |base: Vec3, dir: &Vec3| *Vec3::default().copy(&base).add_scaled_vector(dir, l);
        let mut sum = 0.0;
        let mut add = |e: f64| sum += e * e;
        add(r.wrist.distance_to(&request.wrist));
        add(at(r.wrist, &r.h).distance_to(&at(request.wrist, &hand)));
        if let Some(palm) = request.palm {
            let mut p = palm;
            p.add_scaled_vector(&hand, -palm.dot(&hand)).normalize();
            add(at(r.wrist, &r.palm).distance_to(&at(request.wrist, &p)));
        }
        sqrt(sum)
    }

    fn hand_proxy(&self, q: &[f64; DOFS]) -> Vec3 {
        let r = self.forward(q);
        let mut p = r.wrist;
        p.add_scaled_vector(
            &r.h,
            (self.hand_length * HAND_CONTACT) / TORSO_SAMPLES as f64,
        );
        p
    }

    fn plan(
        &mut self,
        request: &ArmPathRequest,
        start: &[f64; DOFS],
        bounds: &ArmPathBounds,
        environment: &mut dyn ArmPathEnvironment,
    ) -> ArmPathPlanOutput {
        let mut out = self.out(environment.row_count());
        self.solver
            .plan(request, start, &self.context, bounds, environment, &mut out);
        out
    }

    /// Every landmark and frame of `out` against FK of its own q.
    fn assert_exact(&self, out: &ArmPathPlanOutput, frames: f64) {
        let exact = self.forward(&out.q);
        let f = &out.forward;
        for (a, b) in [
            (f.wrist, exact.wrist),
            (f.elbow, exact.elbow),
            (f.u, exact.u),
            (f.l, exact.l),
            (f.h, exact.h),
            (f.palm, exact.palm),
        ] {
            assert!(a.distance_to(&b) < 1e-12);
        }
        for (a, b) in [
            (f.upper_world, exact.upper_world),
            (f.lower_world, exact.lower_world),
            (f.hand_world, exact.hand_world),
        ] {
            assert!(1.0 - a.dot(&b).abs() < frames);
        }
    }
}

fn forward_of(
    calibration: &ArmCalibration,
    context: &ArmForwardContext,
    q: &[f64; DOFS],
) -> ArmForwardResult {
    let mut c = ArmConfiguration::default();
    configuration_from_q(q, &mut c);
    let mut r = ArmForwardResult::default();
    forward_arm(&c, calibration, context, &mut r);
    r
}

fn finger_geometry() -> HandGeometryCalibration {
    let (mut graph, profile) = avatar();
    let rest = rest_table(&graph);
    let axes = solve_finger_axes(&profile, &mut graph);
    let hand = bone(&profile, BoneSlot::arm(ArmSlot::Hand, Side::R));
    let scale = graph.world_scale(hand).x;
    let joints = profile.anatomy.clone().unwrap_or_else(JointTable::human);
    let rest = rest_of(&rest);
    capture_hand_geometry(
        &profile,
        &graph,
        Side::R,
        &|i| Some(rest(i)),
        &axes,
        &joints,
        scale,
    )
}

/// The neutral 60 Hz trace: its fixture, request, bounds and start.
fn neutral() -> (Fixture, ArmPathRequest, ArmPathBounds, [f64; DOFS]) {
    let identity = Quat::default();
    let calibration = ArmCalibration {
        upper: UpperCalibration {
            axis: RIGHT,
            rest: identity,
            front: Vec3::new(0.0, 0.0, -1.0),
        },
        lower: BoneCalibration {
            axis: RIGHT,
            rest: identity,
        },
        hand: HandCalibration {
            axis: RIGHT,
            rest: identity,
            palm: Vec3::new(0.0, -1.0, 0.0),
        },
        radial_sign: -1.0,
        joints: JointTable::human(),
    };
    let context = ArmForwardContext {
        side: Side::R,
        shoulder: Vec3::new(0.155901888668811, 1.1405163252064308, -0.006688540336977538),
        upper_length: 0.17,
        lower_length: 0.14999999999999997,
        up: UP,
        right: RIGHT,
        forward: Vec3::new(0.0, 0.0, -1.0),
        upper_parent_world: Quat::new(
            4.377774469290759e-19,
            0.03068963967145867,
            -0.1329884385763209,
            0.9906423275945099,
        ),
    };
    let h = Fixture::of(
        calibration,
        context,
        finger_geometry(),
        0.1187500000000001,
        0.0011250000000000001,
    );
    let request = ArmPathRequest {
        wrist: Vec3::new(
            0.23258893762054733,
            0.8375989149964106,
            -0.06958939001876399,
        ),
        hand: Vec3::new(
            0.1302542439055869,
            -0.9618774934566418,
            -0.24046937336416044,
        ),
        palm: Some(Vec3::new(
            -0.8799221644217047,
            -0.22391718724853235,
            0.419044243265706,
        )),
        curls: [
            Some(0.24745597271258368),
            Some(0.31225594371769966),
            Some(0.3759045026355887),
            Some(0.43840089115382835),
            Some(0.49974139671977874),
        ],
        spread: [
            Some(0.0),
            Some(-6.759174985994615e-10),
            Some(-3.1398130906790893e-10),
            Some(8.305082845022316e-12),
            Some(3.189180344303935e-10),
        ],
        elbow: Some(Vec3::new(
            0.2070761780500716,
            0.9801702184784808,
            -0.03056987538156583,
        )),
    };
    let w = 0.23333333333333334;
    let bounds = ArmPathBounds {
        lower: [-w, 1.3823428885128457, -w, 0.0, -w, -w, -w],
        upper: [w, 1.8490095551795125, w, w, w, w, w],
    };
    (
        h,
        request,
        bounds,
        [0.0, 1.615676221846179, 0.0, 0.0, 0.0, 0.0, 0.0],
    )
}

fn full_bounds() -> ArmPathBounds {
    let j = JointTable::human();
    ArmPathBounds {
        lower: [
            -PI,
            0.0,
            j.shoulder.rotation.max[0],
            j.elbow.flexion.max[0],
            j.elbow.rotation.max[0],
            j.wrist.flexion.max[0],
            j.wrist.deviation.max[0],
        ],
        upper: [
            PI,
            PI,
            j.shoulder.rotation.max[1],
            j.elbow.flexion.max[1],
            j.elbow.rotation.max[1],
            j.wrist.flexion.max[1],
            j.wrist.deviation.max[1],
        ],
    }
}

fn bounded_around(q: &[f64; DOFS], half_width: f64) -> ArmPathBounds {
    let full = full_bounds();
    ArmPathBounds {
        lower: std::array::from_fn(|i| js_max(full.lower[i], q[i] - half_width)),
        upper: std::array::from_fn(|i| js_min(full.upper[i], q[i] + half_width)),
    }
}

fn pole_q(plane: f64) -> [f64; DOFS] {
    [
        plane,
        0.0,
        0.8775014769549042,
        0.6286143089887103,
        -1.3097985816478976,
        0.29435979269206314,
        0.004239725810632073,
    ]
}

const POLE_PLANE: f64 = -1.0605277708708791;

fn pole_bounds(q: &[f64; DOFS], half_width: f64) -> ArmPathBounds {
    let mut b = bounded_around(q, half_width);
    b.lower[0] = q[0] - half_width;
    b.upper[0] = q[0] + half_width;
    b
}

fn within(q: &[f64; DOFS], b: &ArmPathBounds) -> bool {
    (0..DOFS).all(|i| q[i] >= b.lower[i] && q[i] <= b.upper[i])
}

/// The straight q chord from `start` to `end` at `t`.
fn chord(start: &[f64; DOFS], end: &[f64; DOFS], t: f64) -> [f64; DOFS] {
    std::array::from_fn(|i| start[i] + (end[i] - start[i]) * t)
}

fn moving(status: ArmPathStatus) -> bool {
    matches!(status, ArmPathStatus::Progress | ArmPathStatus::Settled)
}

fn safe_env(offset: f64) -> Env<impl FnMut(usize, &[ArmPathPoint], &mut [ArmPathClearance])> {
    row_env(0, HAND_PROXY, move |p| (p.y + offset, UP))
}

#[test]
fn makes_bounded_progress_toward_a_feasible_fk_goal() {
    let mut h = Fixture::base();
    let start = [0.0, 0.0, 0.0, 0.2, 0.0, 0.0, 0.0];
    let goal = [0.42, 0.64, 0.35, 0.82, 0.28, 0.22, -0.13];
    let request = h.request_at(&goal);
    let bound = full_bounds();
    let out = h.plan(&request, &start, &bound, &mut free());
    assert!(moving(out.status));
    assert!(out.position_error < 0.12);
    assert!(out.iterations > 0);
    assert_ne!(out.q, start);
    assert!(within(&out.q, &bound));
}

#[test]
fn makes_certified_progress_for_the_neutral_target_under_14_60_boxes() {
    let (mut h, request, bound, start) = neutral();
    let initial = h.primary_error_at(&start, &request);
    let mut e = safe_env(100.0);
    let out = h.plan(&request, &start, &bound, &mut e);
    assert!(moving(out.status));
    assert!(out.position_error < initial);
    assert_ne!(out.q, start);
    assert!(out.environment_batches <= 96);
    assert_eq!(e.calls, out.environment_batches);
    assert!(within(&out.q, &bound));
    h.assert_exact(&out, 1e-14);
    for sample in 0..=4096 {
        let q = chord(&start, &out.q, sample as f64 / 4096.0);
        assert!(within(&q, &bound));
        assert!(h.hand_proxy(&q).y + 100.0 >= 0.0);
    }
}

#[test]
fn escapes_a_zero_lift_pole_before_continuing_toward_the_neutral_target() {
    let (mut h, request, _, _) = neutral();
    let start = pole_q(POLE_PLANE);
    let limit = pole_bounds(&start, 14.0 / 60.0);
    let initial = h.primary_error_at(&start, &request);
    let mut e = safe_env(100.0);
    let out = h.plan(&request, &start, &limit, &mut e);
    assert!(moving(out.status));
    assert!(out.q[1] > 0.0);
    assert!(out.position_error < initial);
    assert!(out.environment_batches <= 96);
    assert_eq!(e.calls, out.environment_batches);
    assert!(within(&out.q, &limit));
    h.assert_exact(&out, 1.0);
    for sample in 0..=4096 {
        let q = chord(&start, &out.q, sample as f64 / 4096.0);
        assert!(within(&q, &limit));
        assert!(h.hand_proxy(&q).y + 100.0 >= 0.0);
    }
}

#[test]
fn finds_positive_lift_primary_descent_from_the_pole_plane() {
    for (side, plane) in [
        (Side::R, POLE_PLANE),
        (Side::R, POLE_PLANE + 2.0 * PI),
        (Side::L, POLE_PLANE),
    ] {
        let (mut h, request, _, _) = neutral();
        h.context.side = side;
        let start = pole_q(plane);
        let limit = pole_bounds(&start, 14.0 / 60.0);
        let initial = h.primary_error_at(&start, &request);
        let mut out = h.plan(&request, &start, &limit, &mut free());
        assert!(moving(out.status));
        assert_ne!(out.q[0], start[0]);
        assert!(out.position_error < initial);
        assert!(within(&out.q, &limit));
        // The first plan may end with the lift exactly on its stop; continuing from
        // its result must leave the pole with the error still falling.
        let mut error = out.position_error;
        for _ in 0..3 {
            if out.q[1] > 1e-3 {
                break;
            }
            let from = out.q;
            let b = pole_bounds(&from, 14.0 / 60.0);
            out = h.plan(&request, &from, &b, &mut free());
            assert!(moving(out.status));
            assert!(out.position_error <= error);
            error = out.position_error;
            assert!(within(&out.q, &b));
        }
        assert!(out.q[1] > 1e-3, "{side:?} {plane}");
    }
}

#[test]
fn probes_the_pole_at_the_exact_physical_elevation_scale() {
    let (mut h, request, _, _) = neutral();
    let start = pole_q(POLE_PLANE);
    h.plan(
        &request,
        &start,
        &pole_bounds(&start, 14.0 / 60.0),
        &mut free(),
    );
    let planes = [0.0, PI, PI / 2.0, (3.0 * PI) / 2.0];
    let probes: Vec<(f64, f64)> = h
        .solver
        .trace
        .pole_probes
        .iter()
        .copied()
        .filter(|&(p, l)| planes.contains(&p) && l > 0.0 && l < 1e-4)
        .collect();
    assert_eq!(probes.iter().map(|p| p.0).collect::<Vec<_>>(), planes);
    for (plane, lift) in probes {
        let physical =
            lift * elevation_ceiling(plane, &h.calibration.joints.shoulder.elevation).max;
        assert!(close(physical, CBRT_EPSILON));
    }
}

#[test]
fn keeps_caller_locked_plane_and_lift_bounds_exact_at_the_pole() {
    let (mut h, request, _, _) = neutral();
    let start = pole_q(POLE_PLANE);
    let initial = h.primary_error_at(&start, &request);
    for locked in [0, 1] {
        let mut limit = pole_bounds(&start, 14.0 / 60.0);
        limit.lower[locked] = start[locked];
        limit.upper[locked] = start[locked];
        let out = h.plan(&request, &start, &limit, &mut free());
        assert_eq!(out.status, ArmPathStatus::Stationary);
        assert!(close(out.position_error, initial));
        assert_eq!(out.q, start);
    }
}

#[test]
fn does_not_use_the_pole_gauge_at_a_small_positive_lift() {
    let (mut h, request, _, _) = neutral();
    let mut start = pole_q(POLE_PLANE);
    start[1] = 1e-8;
    let mut limit = pole_bounds(&start, 14.0 / 60.0);
    limit.lower[0] = start[0] - 1e-4;
    limit.upper[0] = start[0] + 1e-4;
    let out = h.plan(&request, &start, &limit, &mut free());
    assert_eq!(out.status, ArmPathStatus::Progress);
    assert_ne!(out.q[0], limit.lower[0]);
    assert_ne!(out.q[0], limit.upper[0]);
    assert!(within(&out.q, &limit));
}

#[test]
fn keeps_the_gauge_move_collision_safe_and_rejects_a_colliding_lift() {
    let (mut h, request, _, _) = neutral();
    let start = pole_q(POLE_PLANE);
    let limit = pole_bounds(&start, 14.0 / 60.0);
    let initial_forward = h.forward(&start);
    let center = h.hand_proxy(&start);
    let initial = h.primary_error_at(&start, &request);
    let mut e = row_env(0, HAND_PROXY, move |p| {
        let d = sub(*p, center);
        (
            -d.length(),
            if d.length_sq() > 0.0 {
                neg(unit(d))
            } else {
                UP
            },
        )
    });
    let out = h.plan(&request, &start, &limit, &mut e);
    assert_eq!(out.status, ArmPathStatus::Progress);
    assert_ne!(out.q[0], start[0]);
    assert_eq!(out.q[1], 0.0);
    let (f, i) = (&out.forward, &initial_forward);
    for (a, b) in [
        (f.u, i.u),
        (f.l, i.l),
        (f.h, i.h),
        (f.palm, i.palm),
        (f.elbow, i.elbow),
        (f.wrist, i.wrist),
    ] {
        assert!(a.distance_to(&b) < 1e-12);
    }
    for (a, b) in [
        (f.upper_world, i.upper_world),
        (f.lower_world, i.lower_world),
        (f.hand_world, i.hand_world),
    ] {
        assert!(a.angle_to(&b) < 1e-7);
    }
    assert!(close(out.position_error, initial));
    assert_eq!(out.max_violation, 0.0);
    assert_eq!(out.environment_batches, e.calls);
    assert!(out.environment_batches <= 96);
    assert!(close(out.clearances[0].distance, 0.0));
}

#[test]
fn shares_the_fixed_sweep_query_budget_across_line_search_halvings() {
    let mut h = Fixture::base();
    h.solver = h.solver(0.001);
    let start = [0.08, 0.48, -0.04, 0.58, 0.01, 0.02, 0.0];
    let goal = [0.95, 1.18, -0.4, 1.25, 0.45, 0.23, -0.13];
    let request = h.request_at(&goal);
    let initial = h.primary_error_at(&start, &request);
    let mut e = safe_env(10.0);
    let out = h.plan(&request, &start, &full_bounds(), &mut e);
    assert!(moving(out.status));
    assert!(out.position_error < initial);
    assert!(out.iterations > 0);
    assert!(out.environment_batches <= 96);
    assert_eq!(e.calls, out.environment_batches);
    for sample in 0..=4096 {
        let q = chord(&start, &out.q, sample as f64 / 4096.0);
        assert!(h.hand_proxy(&q).y + 10.0 >= 0.0);
    }
}

/// The circle the elbow can turn on about the shoulder-wrist axis of `wrist`.
fn elbow_circle(h: &Fixture, wrist: &Vec3) -> (Vec3, Vec3) {
    let n = unit(sub(*wrist, h.context.shoulder));
    let d = wrist.distance_to(&h.context.shoulder);
    let (u, l) = (h.context.upper_length, h.context.lower_length);
    let mut center = h.context.shoulder;
    center.add_scaled_vector(&n, (u * u - l * l + d * d) / (2.0 * d));
    (n, center)
}

fn turned(radial: Vec3, axis: &Vec3, angle: f64, center: &Vec3) -> Vec3 {
    let mut v = radial;
    *v.apply_axis_angle(axis, angle).add(center)
}

#[test]
fn uses_continuous_authored_elbow_guidance_during_primary_progress() {
    for (side, yaw, scale, palm, width, flex, limit) in [
        (Side::R, 0.0, 1.0, true, 0.5, 0.2, 0.04),
        (Side::L, 0.0, 1.0, true, 0.5, 0.2, 0.04),
        (Side::R, 0.6, 0.5, true, 0.5, 0.2, 0.04),
        (Side::L, -0.5, 1.7, true, 0.5, 0.2, 0.04),
        (Side::R, 0.3, 1.0, false, 0.5, 0.2, 0.04),
        (Side::R, 0.0, 1.0, true, 14.0 / 60.0, 0.08, 0.02),
    ] {
        let mut h = Fixture::new(side, yaw, scale);
        let start = [0.3, 0.9, 0.1, 0.8, 0.2, 0.1, 0.05];
        let mut goal = start;
        goal[3] += flex;
        let mut request = h.request_at(&goal);
        if !palm {
            request.palm = None;
        }
        let mut bound = bounded_around(&start, width);
        bound.upper[3] = start[3] + limit;
        let reference = h.plan(&request, &start, &bound, &mut free());
        assert_eq!(reference.status, ArmPathStatus::Progress);
        let (n, center) = elbow_circle(&h, &reference.forward.wrist);
        let radial = sub(reference.forward.elbow, center);
        let span = h.context.upper_length + h.context.lower_length + h.hand_length;
        let mut elbows = Vec::new();
        for sign in [-1.0, 1.0] {
            let target = turned(radial, &n, sign * 0.2, &center);
            let mut solver = h.solver(0.006 * scale);
            let mut e = row_env(0, TORSO_SAMPLES, move |p| (p.y + scale, UP));
            let mut out = h.out(1);
            let r = ArmPathRequest {
                elbow: Some(target),
                ..request
            };
            solver.plan(&r, &start, &h.context, &bound, &mut e, &mut out);
            assert_eq!(out.status, ArmPathStatus::Progress);
            elbows.push(out.forward.elbow);
            assert!(
                out.forward.elbow.distance_to(&target)
                    < reference.forward.elbow.distance_to(&target) - 0.001 * scale
            );
            let ratio = |e: f64| (e / span) * (e / span);
            assert!(ratio(out.position_error) <= ratio(reference.position_error) + EPSILON_2_3);
            let t = &solver.trace;
            let active: Vec<_> = t.retractions.iter().filter(|r| r.accepted).collect();
            assert!(!active.is_empty());
            for event in active {
                assert!(event.primary_change <= EPSILON_2_3);
                assert!(event.elbow_improvement > EPSILON_2_3);
                assert!(event.wrist_movement <= 1e-6 * span);
                assert!(event.hand_movement <= 1e-5);
                if palm {
                    assert!(event.palm_movement <= 1e-5);
                }
            }
            assert!(t.qp_calls.iter().all(|&n| n <= 6));
            assert!(t.candidates.iter().all(|&n| n <= 6));
            assert!(out.iterations <= 6);
            assert_eq!(out.environment_batches, e.calls);
            assert!(e.calls <= 96);
            assert!(close(
                h.primary_error_at(&out.q, &request),
                out.position_error
            ));
            h.assert_exact(&out, 1.0);
            for sample in 0..=1024 {
                let q = chord(&start, &out.q, sample as f64 / 1024.0);
                assert!(within(&q, &bound));
                assert!(h.forward(&q).elbow.y + scale >= 0.0);
            }
        }
        assert!(elbows[0].distance_to(&elbows[1]) > 0.002 * scale);
    }
}

#[test]
fn falls_back_to_the_primary_move_when_retraction_exceeds_tight_wrist_bounds() {
    let mut h = Fixture::base();
    let start = [0.3, 0.9, 0.1, 0.8, 0.2, 0.1, 0.05];
    let mut goal = start;
    goal[3] = 1.0;
    let request = h.request_at(&goal);
    let mut bound = bounded_around(&start, 14.0 / 60.0);
    bound.upper[3] = start[3] + 0.04;
    bound.lower[5] = start[5] - 0.02;
    bound.upper[5] = start[5] + 0.02;
    let reference = h.plan(&request, &start, &bound, &mut free());
    let n = unit(sub(reference.forward.wrist, h.context.shoulder));
    let mut center = h.context.shoulder;
    center.add_scaled_vector(&n, sub(reference.forward.elbow, h.context.shoulder).dot(&n));
    let target = turned(sub(reference.forward.elbow, center), &n, -0.2, &center);
    let mut solver = h.solver(0.006);
    let mut out = h.out(0);
    let r = ArmPathRequest {
        elbow: Some(target),
        ..request
    };
    solver.plan(&r, &start, &h.context, &bound, &mut free(), &mut out);
    assert!(!solver.trace.retractions.is_empty());
    assert!(solver.trace.retractions.iter().all(|r| !r.accepted));
    assert_eq!(bits(&out.q), bits(&reference.q));
    assert_eq!(out.position_error, reference.position_error);
    assert!(within(&out.q, &bound));
}

#[test]
fn keeps_finite_hand_preserving_elbow_guidance_safe() {
    for kind in ["locked", "straight", "pole", "near-pole"] {
        let mut h = Fixture::base();
        let mut start = [0.3, 0.9, 0.1, 0.8, 0.2, 0.1, 0.05];
        match kind {
            "straight" => start[3] = 0.0,
            "pole" => start[1] = 0.0,
            "near-pole" => start[1] = 1e-4,
            _ => {}
        }
        let initial = h.forward(&start);
        let mut elbow = initial.elbow;
        elbow.add(&Vec3::new(0.01, 0.005, 0.01));
        let request = ArmPathRequest {
            elbow: Some(elbow),
            ..h.request_at(&start)
        };
        let bound = bounded_around(&start, if kind == "locked" { 0.0 } else { 14.0 / 60.0 });
        let mut e = row_env(0, TORSO_SAMPLES, |p| (p.dot(&UP) + 1.0, UP));
        let out = h.plan(&request, &start, &bound, &mut e);
        assert!(out.q.iter().all(|v| v.is_finite()));
        assert!(out.forward.wrist.distance_to(&initial.wrist) < 1e-6);
        assert!(out.forward.h.distance_to(&initial.h) < 1e-5);
        assert!(out.forward.palm.distance_to(&initial.palm) < 1e-5);
        if kind == "locked" || kind == "straight" {
            assert_eq!(out.q, start, "{kind}");
        }
        assert_eq!(out.environment_batches, e.calls);
        assert!(e.calls <= 96);
        assert!(out.iterations <= 6);
        assert!(close(
            h.primary_error_at(&out.q, &request),
            out.position_error
        ));
        for sample in 0..=512 {
            let q = chord(&start, &out.q, sample as f64 / 512.0);
            assert!(within(&q, &bound));
            assert!(h.forward(&q).elbow.y + 1.0 >= 0.0);
        }
    }
}

#[test]
fn respects_an_elbow_plane_during_secondary_motion() {
    for blocking in [true, false] {
        let mut h = Fixture::base();
        let start = [0.3, 0.9, 0.1, 0.8, 0.2, 0.1, 0.05];
        let initial = h.forward(&start);
        let n = unit(sub(initial.wrist, h.context.shoulder));
        let mut center = h.context.shoulder;
        center.add_scaled_vector(&n, sub(initial.elbow, h.context.shoulder).dot(&n));
        let radial = sub(initial.elbow, center);
        let target = turned(radial, &n, -0.1, &center);
        let request = ArmPathRequest {
            elbow: Some(target),
            ..h.request_at(&start)
        };
        let bound = bounded_around(&start, 14.0 / 60.0);
        let reference = h.plan(&request, &start, &bound, &mut free());
        assert!(reference.forward.elbow.distance_to(&initial.elbow) > 0.001);
        let mut normal = if blocking {
            unit(*Vec3::default().cross_vectors(&n, &radial))
        } else {
            n
        };
        let middle = chord(&start, &reference.q, 0.5);
        if !blocking && normal.dot(&sub(h.forward(&middle).elbow, initial.elbow)) < 0.0 {
            normal.negate();
        }
        let base = initial.elbow;
        let mut e = row_env(0, TORSO_SAMPLES, move |p| {
            (normal.dot(&sub(*p, base)), normal)
        });
        let mut solver = h.solver(0.006);
        let mut out = h.out(1);
        solver.plan(&request, &start, &h.context, &bound, &mut e, &mut out);
        if blocking {
            assert!(normal.dot(&sub(target, initial.elbow)) < -0.001);
            assert!(out.forward.elbow.distance_to(&target) > 0.001);
        } else {
            assert!(solver.trace.retractions.iter().any(|r| r.accepted));
            assert!(out.forward.elbow.distance_to(&initial.elbow) > 0.001);
        }
        assert!(out.forward.wrist.distance_to(&initial.wrist) < 1e-6);
        assert!(out.forward.h.distance_to(&initial.h) < 1e-5);
        assert!(out.forward.palm.distance_to(&initial.palm) < 1e-5);
        assert_eq!(out.environment_batches, e.calls);
        assert!(e.calls <= 96);
        assert!(out.iterations <= 6);
        for sample in 0..=2048 {
            let q = chord(&start, &out.q, sample as f64 / 2048.0);
            assert!(normal.dot(&sub(h.forward(&q).elbow, initial.elbow)) >= -1e-10);
            assert!(within(&q, &bound));
        }
    }
}

#[test]
fn reserves_one_final_chord_certificate_through_several_gn_endpoints() {
    let mut h = Fixture::base();
    let start = [0.3, 0.9, 0.1, 0.8, 0.2, 0.1, 0.05];
    let goal = [0.35, 1.0, 0.15, 0.9, 0.25, 0.1, 0.05];
    let request = h.request_at(&goal);
    let bound = bounded_around(&start, 14.0 / 60.0);
    let reference = h.plan(&request, &start, &bound, &mut free());
    assert_eq!(reference.status, ArmPathStatus::Settled);
    h.solver = h.solver(0.003);
    let mut e = safe_env(1.0);
    let out = h.plan(&request, &start, &bound, &mut e);
    assert_eq!(out.status, ArmPathStatus::Settled);
    assert!(out.position_error < 1e-5);
    assert!(out.iterations > 1 && out.iterations <= 6);
    assert_eq!(out.environment_batches, e.calls);
    assert!(e.calls <= 96);
    assert!(close(
        h.primary_error_at(&out.q, &request),
        out.position_error
    ));
    for sample in 0..=2048 {
        let q = chord(&start, &out.q, sample as f64 / 2048.0);
        assert!(within(&q, &bound));
        assert!(h.hand_proxy(&q).y + 1.0 >= 0.0);
    }
}

#[test]
fn rejects_an_uncertified_sphere_crossing() {
    for incompatible_elbow in [false, true] {
        let mut h = Fixture::base();
        h.solver = h.solver(0.003);
        let start = [0.0, 0.9, 0.1, 0.8, 0.2, 0.1, 0.05];
        let mut goal = start;
        goal[0] = 0.3;
        if incompatible_elbow {
            goal[3] += 0.2;
        }
        let mut middle = start;
        middle[0] = 0.15;
        let center = h.hand_proxy(&middle);
        let radius = 0.008;
        let mut bound = ArmPathBounds {
            lower: start,
            upper: start,
        };
        bound.upper[0] = goal[0];
        let request = h.request_at(&goal);
        // A local query domain exposes the interior obstacle during the chord
        // replay, while both clear endpoints have no active separating plane.
        let mut e = env(1, move |_, points, rows| {
            let (d, n) = sphere_row(&points[HAND_PROXY].position, &center, radius);
            set_row(&mut rows[0], 0, HAND_PROXY, d < 0.012, d, n);
        });
        let out = h.plan(&request, &start, &bound, &mut e);
        let certificates = &h.solver.trace.certificates;
        assert!(
            certificates.iter().any(|c| !c.certified),
            "{certificates:?}"
        );
        if incompatible_elbow {
            let last = certificates.last().unwrap();
            assert_eq!(last.iteration, 6);
            assert_eq!(out.iterations, 6);
            assert_eq!(out.q, last.checkpoint);
        } else {
            assert!(certificates[0].settled);
            assert!(certificates[0].iteration < 6);
            assert!(out.iterations > certificates[0].iteration);
        }
        for event in certificates.iter().filter(|c| !c.certified) {
            assert!(h.hand_proxy(&event.attempted).distance_to(&center) - radius > 0.0);
            assert_eq!(event.returned, event.checkpoint);
        }
        assert_eq!(out.status, ArmPathStatus::Progress);
        assert!(out.q[0] > 0.0 && out.q[0] < middle[0]);
        assert_eq!(e.calls, out.environment_batches);
        assert!(e.calls <= 96);
        assert!(close(
            out.position_error,
            h.primary_error_at(&out.q, &request)
        ));
        h.assert_exact(&out, 1e-12);
        assert!(close(
            out.clearances[0].distance,
            h.hand_proxy(&out.q).distance_to(&center) - radius
        ));
        for sample in 0..=2048 {
            let q = chord(&start, &out.q, sample as f64 / 2048.0);
            assert!(h.hand_proxy(&q).distance_to(&center) - radius >= -1e-9);
        }
    }
}

#[test]
fn protects_the_exact_final_certificate_reservation() {
    for fits in [true, false] {
        let h = Fixture::base();
        let mut solver = h.solver(0.003);
        let start = [0.3, 0.9, 0.1, 0.8, 0.2, 0.1, 0.05];
        let goal = [0.35, 1.0, 0.15, 0.9, 0.25, 0.1, 0.05];
        let request = h.request_at(&goal);
        let bound = bounded_around(&start, 14.0 / 60.0);
        let mut e = safe_env(1.0);
        let mut out = h.out(1);
        solver.plan(&request, &start, &h.context, &bound, &mut e, &mut out);
        assert_eq!(out.status, ArmPathStatus::Settled);
        let mut resolved = ResolvedBounds::default();
        assert!(create_bounds(&h.calibration, &bound, &mut resolved));
        // Reuse real FK, endpoint sampling and preflight, then position only the
        // spent-work counter at the two adjacent admission boundaries.
        solver.environment_batches = 0;
        solver.states[CANDIDATE].q = solver.states[CURRENT].q;
        assert!(solver.evaluate_plan_candidate(&h.context, &resolved, &mut e, 0));
        solver.accept_plan_candidate(&e);
        let reserved = solver.reserved_sweep_count;
        let fractions = solver.reserved_sweep_fractions[..reserved].to_vec();
        let current = solver.states[CURRENT].q;
        assert!(reserved > 3);
        solver.environment_batches = 96 - reserved - usize::from(fits);
        e.calls = 0;
        if !fits {
            solver.states[CANDIDATE].q = start;
        }
        assert_eq!(
            solver.evaluate_plan_candidate(&h.context, &resolved, &mut e, 0),
            fits
        );
        assert_eq!(e.calls, usize::from(fits));
        if fits {
            solver.accept_plan_candidate(&e);
        } else {
            assert_eq!(solver.prepared_sweep_count, 3);
            assert_eq!(solver.reserved_sweep_count, reserved);
            assert_eq!(solver.reserved_sweep_fractions[..reserved], fractions[..]);
        }
        assert!(!solver.current_is_certified);
        assert!(solver.certify_current(&h.context, &resolved, &mut e));
        assert_eq!(solver.environment_batches, 96);
        assert_eq!(e.calls, reserved + usize::from(fits));
        assert_eq!(solver.states[CURRENT].q, current);
        assert!(solver.current_is_certified);
    }
}

#[test]
fn reports_an_unreachable_request_as_finite_stationary_progress() {
    let mut h = Fixture::base();
    let request = ArmPathRequest {
        wrist: Vec3::new(8.0, 4.0, -7.0),
        hand: FORWARD,
        palm: Some(UP),
        curls: EMPTY_SPEC,
        spread: EMPTY_SPEC,
        elbow: None,
    };
    let mut next = [0.0, 0.3, 0.0, 0.4, 0.0, 0.0, 0.0];
    let mut out = h.out(0);
    for _ in 0..10 {
        out = h.plan(&request, &next, &full_bounds(), &mut free());
        if out.status != ArmPathStatus::Progress {
            break;
        }
        next = out.q;
    }
    assert_eq!(out.status, ArmPathStatus::Stationary);
    assert!(out.position_error > 1.0 && out.position_error.is_finite());
    assert!(out.q.iter().all(|v| v.is_finite()));
    assert_eq!(out.max_violation, 0.0);
}

#[test]
fn keeps_q_in_the_exact_rendered_frame() {
    for (side, yaw, scale) in [
        (Side::R, 0.0, 1.0),
        (Side::L, 0.0, 1.0),
        (Side::R, 0.7, 1.0),
        (Side::R, 0.0, 0.01),
        (Side::L, 0.7, 0.01),
    ] {
        let mut h = Fixture::new(side, yaw, scale);
        let start = [0.0, 0.18, 0.1, 0.5, 0.02, 0.04, -0.02];
        let request = h.request_at(&start);
        let out = h.plan(&request, &start, &full_bounds(), &mut free());
        let exact = h.forward(&out.q);
        assert_eq!(out.status, ArmPathStatus::Settled);
        assert!(out.forward.wrist.distance_to(&exact.wrist) < 1e-12);
        assert!(1.0 - out.forward.hand_world.dot(&exact.hand_world).abs() < 1e-14);
        assert!(out.position_error < 1e-7 * scale + 1e-12);
    }
}

#[test]
fn rejects_an_empty_strict_bound_without_changing_the_start() {
    let mut h = Fixture::base();
    let start = [0.0, 0.2, 0.0, 0.3, 0.0, 0.0, 0.0];
    let mut strict = full_bounds();
    strict.lower[0] = 0.1;
    strict.upper[0] = 0.05;
    let request = h.request_at(&[0.4, 0.5, 0.3, 0.7, 0.0, 0.0, 0.0]);
    let out = h.plan(&request, &start, &strict, &mut free());
    assert_eq!(out.status, ArmPathStatus::Blocked);
    assert_eq!(out.q, start);
}

#[test]
fn marks_an_invalid_world_frame_blocked_before_querying_clearance() {
    let mut h = Fixture::base();
    let start = [0.02, 0.28, 0.05, 0.46, 0.02, 0.04, -0.03];
    let request = h.request_at(&start);
    h.context.right = h.context.up;
    let mut e = env(1, |_, _, _| {});
    let out = h.plan(&request, &start, &full_bounds(), &mut e);
    assert_eq!(out.status, ArmPathStatus::Blocked);
    assert_eq!(out.q, start);
    assert_eq!(out.position_error, f64::INFINITY);
    assert_eq!(out.orientation_error, f64::INFINITY);
    assert_eq!(out.max_violation, f64::INFINITY);
    assert_eq!(out.environment_batches, 0);
    assert_eq!(e.calls, 0);
}

/// The panic message of `f`, which must panic.
fn panic_of(f: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(f)).expect_err("no panic");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_default()
}

#[test]
fn rejects_a_stable_key_that_changes_its_point_index_between_states() {
    let mut h = Fixture::base();
    let start = [0.02, 0.28, 0.05, 0.46, 0.02, 0.04, -0.03];
    let request = h.request_at(&[0.42, 0.64, 0.35, 0.82, 0.28, 0.22, -0.13]);
    let mut e = env(1, |n, _, rows| {
        let point = HAND_PROXY + usize::from(n > 1);
        set_row(
            &mut rows[0],
            0,
            point,
            false,
            f64::INFINITY,
            Vec3::default(),
        );
    });
    let message = panic_of(|| {
        h.plan(&request, &start, &full_bounds(), &mut e);
    });
    assert!(message.contains("stable point index"), "{message}");
}

#[test]
fn rejects_a_broken_row_contract_and_resets_it_for_the_next_call() {
    for (fail_at, fault, message) in [
        (1, "duplicate", "unique stable keys"),
        (1, "point-range", "valid point indices"),
        (1, "omitted-row", "unique stable keys"),
        (1, "distance", "finite distance"),
        (1, "normal", "nonzero finite normal"),
        (2, "changed-key", "stable and unique"),
        (2, "duplicate", "stable and unique"),
        (2, "changed-point", "stable point index"),
        (2, "omitted-distance", "finite distance"),
        (2, "omitted-normal", "nonzero finite normal"),
    ] {
        let mut h = Fixture::base();
        let start = [0.02, 0.28, 0.05, 0.46, 0.02, 0.04, -0.03];
        let request = h.request_at(&[0.42, 0.64, 0.35, 0.82, 0.28, 0.22, -0.13]);
        let mut out = h.out(2);
        let mut e = env(2, |n, _, rows| {
            let failing = n == fail_at;
            for (slot, row) in rows.iter_mut().enumerate() {
                if failing && fault == "omitted-row" && slot == 1 {
                    continue;
                }
                row.key = Some(slot as u32);
                row.point_index = Some(slot);
                row.valid = true;
                if !(failing && fault == "omitted-distance" && slot == 0) {
                    row.distance = 1.0;
                }
                if !(failing && fault == "omitted-normal" && slot == 0) {
                    row.normal = UP;
                }
            }
            if !failing {
                return;
            }
            match fault {
                "duplicate" => {
                    rows[0].key = rows[1].key;
                    rows[0].point_index = rows[1].point_index;
                    // Registration errors must precede this invalid value on the first query.
                    if fail_at == 1 {
                        rows[0].distance = f64::NAN;
                    }
                }
                "point-range" => {
                    rows[0].distance = f64::NAN;
                    rows[1].point_index = None;
                }
                "distance" => rows[0].distance = f64::NAN,
                "normal" => rows[0].normal = Vec3::default(),
                "changed-key" => rows[0].key = Some(99),
                "changed-point" => rows[0].point_index = Some(2),
                _ => {}
            }
        });
        let got = panic_of(|| {
            h.solver.plan(
                &request,
                &start,
                &h.context,
                &full_bounds(),
                &mut e,
                &mut out,
            );
        });
        assert!(got.contains(message), "{fault}: {got}");
        assert_eq!(e.calls, fail_at, "{fault}");

        // A new public call establishes its own key order and point identities, even after a panic.
        let recovery = || {
            env(2, |_, _, rows: &mut [ArmPathClearance]| {
                for (slot, row) in rows.iter_mut().enumerate() {
                    set_row(row, 100 + (1 - slot as u32), 2 - slot, true, 1.0, UP);
                }
            })
        };
        let settled = h.request_at(&start);
        assert!(h.solver.restore_endpoint(
            &settled,
            &start,
            &h.context,
            &full_bounds(),
            &mut recovery(),
            &mut out
        ));
        let mut fresh = Fixture::base();
        let mut fresh_out = fresh.out(2);
        fresh.solver.restore_endpoint(
            &settled,
            &start,
            &h.context,
            &full_bounds(),
            &mut recovery(),
            &mut fresh_out,
        );
        assert_eq!(out, fresh_out, "{fault}");
        assert_eq!(out.environment_batches, 1);
    }
}

fn entering_plane(
    point: usize,
    axis: Vec3,
    activation: f64,
    offset: f64,
) -> Env<impl FnMut(usize, &[ArmPathPoint], &mut [ArmPathClearance])> {
    env(1, move |_, points, rows| {
        let c = points[point].position.dot(&axis);
        let valid = c >= activation;
        if valid {
            set_row(&mut rows[0], 0, point, true, offset - c, neg(axis));
        } else {
            set_row(
                &mut rows[0],
                0,
                point,
                false,
                f64::INFINITY,
                Vec3::default(),
            );
        }
    })
}

#[test]
fn keeps_reused_plan_and_restore_calls_identical_to_fresh_solvers() {
    let mut h = Fixture::base();
    let start = [0.04, 0.52, 0.06, 0.6, 0.01, 0.03, 0.0];
    let goal = [0.66, 0.9, 0.28, 1.0, 0.22, 0.18, -0.07];
    let request = h.request_at(&goal);
    let (from, to) = (h.hand_proxy(&start), h.hand_proxy(&goal));
    let axis = unit(sub(to, from));
    let origin = from.dot(&axis);
    let travel = to.dot(&axis) - origin;
    let mut obstacle = entering_plane(
        HAND_PROXY,
        axis,
        origin + travel * 0.08,
        origin + travel * 0.46,
    );
    let mut active = 0;
    let obstructed = {
        let mut e = env(1, |n, points, rows| {
            (obstacle.fill)(n, points, rows);
            active += usize::from(rows[0].valid);
        });
        h.plan(&request, &start, &full_bounds(), &mut e)
    };
    assert_eq!(obstructed.status, ArmPathStatus::Progress);
    // The obstacle must have shaped the plan: its row was live and the answer differs from a free one.
    assert!(active > 0);
    let free_out = Fixture::base().plan(&request, &start, &full_bounds(), &mut free());
    let deviation = (0..DOFS)
        .map(|i| (obstructed.q[i] - free_out.q[i]).abs())
        .fold(0.0, js_max);
    assert!(deviation >= 1e-3);

    let mut fresh = Fixture::base();
    for (call, rows) in [2usize, 2, 3, 0, 1, 2].into_iter().enumerate() {
        let mut traces: Vec<Vec<Vec<f64>>> = Vec::new();
        let mut outputs = Vec::new();
        for f in [&mut h, &mut fresh] {
            let mut trace: Vec<Vec<f64>> = Vec::new();
            let mut out = f.out(rows);
            {
                let mut e = env(rows, |_, points, out_rows| {
                    trace.push(
                        points
                            .iter()
                            .flat_map(|p| [p.position.x, p.position.y, p.position.z])
                            .collect(),
                    );
                    let n = out_rows.len();
                    for (slot, row) in out_rows.iter_mut().enumerate() {
                        let index = (slot + call + trace.len()) % n;
                        let valid = index.is_multiple_of(2);
                        let normal = if valid { UP } else { Vec3::default() };
                        let d = if valid { 1.0 } else { f64::INFINITY };
                        set_row(
                            row,
                            (call * 100 + index) as u32,
                            index + call,
                            valid,
                            d,
                            normal,
                        );
                    }
                });
                if call.is_multiple_of(2) {
                    f.solver.plan(
                        &request,
                        &start,
                        &f.context,
                        &full_bounds(),
                        &mut e,
                        &mut out,
                    );
                } else {
                    assert!(f.solver.restore_endpoint(
                        &request,
                        &start,
                        &f.context,
                        &full_bounds(),
                        &mut e,
                        &mut out
                    ));
                }
            }
            assert_eq!(out.environment_batches, trace.len());
            assert!(out.environment_batches <= 96);
            traces.push(trace);
            outputs.push(out);
        }
        assert_eq!(traces[0], traces[1]);
        assert_eq!(outputs[0], outputs[1]);
        if rows > 0 && call.is_multiple_of(2) {
            assert!(traces[0].len() > 1);
        }
    }
}

/// The curled index fingertip pushed into a plane or a sphere; see the TS fixture.
fn curled_finger_collision(
    on_sphere: bool,
) -> (
    Fixture,
    ArmPathRequest,
    [f64; DOFS],
    usize,
    Vec3,
    Vec3,
    Vec3,
    f64,
    ArmPathBounds,
) {
    let mut h = Fixture::fingers();
    let start = [0.1, 0.45, 0.1, 0.55, 0.0, 0.0, 0.0];
    let mut curls = EMPTY_SPEC;
    curls[Finger::Index as usize] = Some(0.8);
    let request = ArmPathRequest {
        curls,
        ..h.request_at(&start)
    };
    let out = h.plan(&request, &start, &full_bounds(), &mut free());
    let point = out
        .points
        .iter()
        .position(|p| {
            p.finger == Some(Finger::Index) && p.joint_index == Some(2) && p.tip == Some(true)
        })
        .expect("the index fingertip");
    let curled = out.points[point].position;
    let open_request = ArmPathRequest {
        curls: EMPTY_SPEC,
        ..request
    };
    let open = h
        .plan(&open_request, &start, &full_bounds(), &mut free())
        .points[point]
        .position;
    let mut q_plus = start;
    q_plus[0] += 0.25;
    let plus_request = ArmPathRequest {
        curls,
        ..h.request_at(&q_plus)
    };
    let plus = h
        .plan(&plus_request, &q_plus, &full_bounds(), &mut free())
        .points[point]
        .position;
    let outward = unit(sub(plus, curled));
    let boundary = curled.dot(&outward) + 0.002;
    let mut center = curled;
    center.add_scaled_vector(&outward, -0.05);
    let mut restricted = full_bounds();
    restricted.lower = start;
    restricted.upper = start;
    restricted.upper[0] = start[0] + 0.4;
    (
        h,
        request,
        start,
        point,
        curled,
        open,
        if on_sphere { center } else { outward },
        boundary,
        restricted,
    )
}

fn finger_env(
    on_sphere: bool,
    point: usize,
    v: Vec3,
    boundary: f64,
) -> Env<impl FnMut(usize, &[ArmPathPoint], &mut [ArmPathClearance])> {
    row_env(0, point, move |p| {
        if on_sphere {
            sphere_row(p, &v, 0.052)
        } else {
            (p.dot(&v) - boundary, v)
        }
    })
}

#[test]
fn restores_a_newly_colliding_curled_fingertip_through_a_bounded_endpoint_move() {
    for on_sphere in [false, true] {
        let (mut h, request, start, point, curled, open, v, boundary, restricted) =
            curled_finger_collision(on_sphere);
        assert!(open.distance_to(&curled) > 1e-3);
        let mut e = finger_env(on_sphere, point, v, boundary);
        let collision = h.plan(&request, &start, &restricted, &mut e);
        // The start is pushed clear before planning.
        assert_ne!(collision.status, ArmPathStatus::Blocked);
        assert!(collision.max_violation <= 64.0 * f64::EPSILON);
        assert!(collision.clearances[0].distance >= -1e-12);
        let mut out = h.out(1);
        assert!(h.solver.restore_endpoint(
            &request,
            &start,
            &h.context,
            &restricted,
            &mut e,
            &mut out
        ));
        assert!(out.max_violation <= 64.0 * f64::EPSILON);
        assert!(out.clearances[0].distance >= -1e-12);
        assert!(out.q[0] > start[0]);
        assert_eq!(out.q[1..], start[1..]);
        assert!(out.forward.wrist.distance_to(&h.forward(&out.q).wrist) < 1e-12);
    }
}

#[test]
fn clears_a_start_pushed_into_the_face_and_then_plans() {
    let mut h = Fixture::base();
    let start = [0.05, 0.54, 0.08, 0.62, 0.02, 0.04, 0.0];
    let goal = [0.52, 0.84, 0.26, 0.94, 0.2, 0.16, -0.06];
    let request = h.request_at(&goal);
    let from = h.hand_proxy(&start);
    // The surface faces the goal and has moved 1 mm past the start's proxy.
    let axis = unit(sub(from, h.hand_proxy(&goal)));
    let out = h.plan(
        &request,
        &start,
        &full_bounds(),
        &mut plane(HAND_PROXY, axis, from.dot(&axis) - 1e-3),
    );
    assert_ne!(out.status, ArmPathStatus::Blocked);
    assert!(out.max_violation <= 64.0 * f64::EPSILON);
    assert!(out.clearances[0].distance >= -1e-12);
    assert!(out.iterations >= 1);
    assert!(h.solver.trace.push_clears > 0);
}

#[test]
fn fails_restoration_under_a_locked_infeasible_box_and_resets_the_output() {
    let (mut h, request, start, point, _, _, v, boundary, _) = curled_finger_collision(false);
    let locked = ArmPathBounds {
        lower: start,
        upper: start,
    };
    let mut out = h.out(1);
    let mut e = finger_env(false, point, v, boundary);
    assert!(
        !h.solver
            .restore_endpoint(&request, &start, &h.context, &locked, &mut e, &mut out)
    );
    assert_eq!(out.status, ArmPathStatus::Blocked);
    assert_eq!(out.q, start);
    assert_eq!(out.max_violation, f64::INFINITY);
    assert_eq!(out.position_error, f64::INFINITY);
    assert!(out.points.iter().all(|p| p.position.length_sq() == 0.0));
}

#[test]
fn clears_a_surface_whose_normal_gains_a_sixth_of_each_step() {
    let mut h = Fixture::base();
    let start = [0.05, 0.54, 0.08, 0.62, 0.02, 0.04, 0.0];
    let request = h.request_at(&start);
    let from = h.hand_proxy(&start);
    let axis = unit(sub(
        from,
        h.hand_proxy(&[0.52, 0.84, 0.26, 0.94, 0.2, 0.16, -0.06]),
    ));
    let mut side = axis;
    side.cross(&UP);
    // The reported normal leans 81 degrees off the plane's own, as a corner of the box does.
    let mut normal = neg(axis);
    normal.multiply_scalar(0.16);
    normal.add_scaled_vector(&unit(side), (1.0f64 - 0.16 * 0.16).sqrt());
    let offset = from.dot(&axis) - 1e-4;
    let mut e = row_env(0, HAND_PROXY, move |p| (offset - p.dot(&axis), normal));
    let mut out = h.out(1);
    assert!(h.solver.restore_endpoint(
        &request,
        &start,
        &h.context,
        &full_bounds(),
        &mut e,
        &mut out
    ));
    assert!(out.max_violation <= 64.0 * f64::EPSILON);
    assert!(out.clearances[0].distance >= -1e-12);
}

#[test]
fn returns_an_already_feasible_endpoint_unchanged() {
    let mut h = Fixture::base();
    let start = [0.02, 0.28, 0.05, 0.46, 0.02, 0.04, -0.03];
    let request = h.request_at(&start);
    let mut out = h.out(0);
    assert!(h.solver.restore_endpoint(
        &request,
        &start,
        &h.context,
        &full_bounds(),
        &mut free(),
        &mut out
    ));
    assert_eq!(out.status, ArmPathStatus::Settled);
    assert_eq!(out.q, start);
    assert_eq!(out.max_violation, 0.0);
}

#[test]
fn rejects_an_invalid_restoration_frame_with_the_start() {
    let mut h = Fixture::base();
    let start = [0.02, 0.28, 0.05, 0.46, 0.02, 0.04, -0.03];
    let request = h.request_at(&start);
    h.context.right = h.context.up;
    let mut out = h.out(0);
    assert!(!h.solver.restore_endpoint(
        &request,
        &start,
        &h.context,
        &full_bounds(),
        &mut free(),
        &mut out
    ));
    assert_eq!(out.status, ArmPathStatus::Blocked);
    assert_eq!(out.q, start);
    assert_eq!(out.max_violation, f64::INFINITY);
}

#[test]
fn converges_through_repeated_absolute_trust_bounds() {
    let mut h = Fixture::base();
    let mut q = [0.02, 0.28, 0.05, 0.46, 0.02, 0.04, -0.03];
    let request = h.request_at(&[0.58, 0.92, -0.32, 1.05, 0.35, 0.23, -0.15]);
    let mut previous = h.primary_error_at(&q, &request);
    let mut status = ArmPathStatus::Progress;
    for _ in 0..12 {
        if status != ArmPathStatus::Progress {
            break;
        }
        let out = h.plan(&request, &q, &bounded_around(&q, 0.18), &mut free());
        status = out.status;
        assert!(out.position_error <= previous + 1e-9);
        assert!(out.q.iter().all(|v| v.is_finite()));
        q = out.q;
        previous = out.position_error;
    }
    assert_eq!(status, ArmPathStatus::Settled);
    assert!(previous < 1e-5);
}

#[test]
fn keeps_an_accepted_transition_on_the_safe_side_of_a_plane() {
    let mut h = Fixture::base();
    let start = [0.05, 0.54, 0.08, 0.62, 0.02, 0.04, 0.0];
    let goal = [0.72, 0.92, 0.32, 1.04, 0.24, 0.19, -0.08];
    let request = h.request_at(&goal);
    let (from, to) = (h.hand_proxy(&start), h.hand_proxy(&goal));
    let axis = unit(sub(to, from));
    let offset = (from.dot(&axis) + to.dot(&axis)) / 2.0;
    let initial = h.primary_error_at(&start, &request);
    let out = h.plan(
        &request,
        &start,
        &full_bounds(),
        &mut plane(HAND_PROXY, axis, offset),
    );
    assert_eq!(out.status, ArmPathStatus::Progress);
    assert!(out.position_error < initial);
    assert!(out.clearances[0].distance >= -1e-10);
    assert!((0..4).any(|i| (out.q[i] - start[i]).abs() > 1e-5));
    assert!(out.environment_batches <= 96);
    for sample in 0..=1024 {
        let q = chord(&start, &out.q, sample as f64 / 1024.0);
        assert!(offset - h.hand_proxy(&q).dot(&axis) >= -1e-9);
    }
}

#[test]
fn allows_a_zero_clearance_tangent_move_when_every_swept_sample_is_safe() {
    let mut h = Fixture::base();
    let start = [0.05, 0.54, 0.08, 0.62, 0.02, 0.04, 0.0];
    let goal = [0.52, 0.84, 0.26, 0.94, 0.2, 0.16, -0.06];
    let request = h.request_at(&goal);
    let (from, to) = (h.hand_proxy(&start), h.hand_proxy(&goal));
    let travel = sub(to, from);
    let mut tangent = travel;
    tangent.cross(&UP);
    if tangent.length_sq() < 1e-12 {
        tangent.cross_vectors(&travel, &RIGHT);
    }
    tangent.normalize();
    let offset = from.dot(&tangent);
    assert!(close(to.dot(&tangent), offset));
    let initial = h.primary_error_at(&start, &request);
    let out = h.plan(
        &request,
        &start,
        &full_bounds(),
        &mut plane(HAND_PROXY, tangent, offset),
    );
    assert!(moving(out.status));
    assert!(out.position_error < initial);
    assert!(out.clearances[0].distance >= -1e-10);
    assert!(out.environment_batches <= 96);
    for sample in 0..=1024 {
        let q = chord(&start, &out.q, sample as f64 / 1024.0);
        assert!(offset - h.hand_proxy(&q).dot(&tangent) >= -1e-9);
    }
}

#[test]
fn keeps_an_approaching_plane_active_at_any_gradient_magnitude() {
    for magnitude in [1.0, 8.0] {
        let mut h = Fixture::base();
        let start = [0.0, 0.5, 0.0, 0.7, 0.0, 0.0, 0.0];
        let mut goal = start;
        goal[5] = 0.4;
        let mut contact = start;
        contact[5] = 0.1;
        let palm = h.forward(&start).palm;
        let offset = h.hand_proxy(&contact).dot(&palm);
        let mut distances = Vec::new();
        let mut strict = ArmPathBounds {
            lower: start,
            upper: start,
        };
        strict.upper[5] = goal[5];
        let request = h.request_at(&goal);
        let out = {
            let mut e = env(1, |_, points, rows| {
                let d = offset - points[HAND_PROXY].position.dot(&palm);
                distances.push(d);
                let mut n = palm;
                n.multiply_scalar(-magnitude);
                set_row(&mut rows[0], 0, HAND_PROXY, true, magnitude * d, n);
            });
            h.plan(&request, &start, &strict, &mut e)
        };
        assert_eq!(out.status, ArmPathStatus::Progress);
        assert!(out.q[5] > 0.0);
        assert!(distances.len() > 1);
        assert!(distances[0] > 0.0);
        // Only wrist flex moves here, so its sine arc stays inside the plane
        // when the linear clearance constraint bounds the first proposed step.
        assert!(distances[1] >= -1e-10);
        assert_eq!(out.environment_batches, distances.len());
        assert!(out.environment_batches <= 96);
        assert!(out.forward.wrist.distance_to(&h.forward(&out.q).wrist) < 1e-12);
    }
}

#[test]
fn relinearizes_a_row_that_becomes_valid_inside_its_query_domain() {
    let mut h = Fixture::base();
    let start = [0.04, 0.52, 0.06, 0.6, 0.01, 0.03, 0.0];
    let goal = [0.66, 0.9, 0.28, 1.0, 0.22, 0.18, -0.07];
    let request = h.request_at(&goal);
    let (from, to) = (h.hand_proxy(&start), h.hand_proxy(&goal));
    let axis = unit(sub(to, from));
    let coordinate = from.dot(&axis);
    let travel = to.dot(&axis) - coordinate;
    let (activation, offset) = (coordinate + travel * 0.08, coordinate + travel * 0.46);
    let initial = h.primary_error_at(&start, &request);
    let out = h.plan(
        &request,
        &start,
        &full_bounds(),
        &mut entering_plane(HAND_PROXY, axis, activation, offset),
    );
    assert_eq!(out.status, ArmPathStatus::Progress);
    assert!(out.position_error < initial);
    assert_eq!(out.max_violation, 0.0);
    assert!(out.environment_batches <= 96);
    for sample in 0..=1024 {
        let q = chord(&start, &out.q, sample as f64 / 1024.0);
        let c = h.hand_proxy(&q).dot(&axis);
        if c >= activation {
            assert!(offset - c >= -1e-9);
        }
    }
}

#[test]
fn handles_a_sphere_with_stable_keys_and_rows_in_changing_order() {
    let mut h = Fixture::new(Side::L, 0.7, 0.01);
    let start = [0.08, 0.48, -0.04, 0.58, 0.01, 0.02, 0.0];
    let goal = [0.58, 0.86, -0.28, 0.98, 0.3, 0.18, -0.1];
    let request = h.request_at(&goal);
    let from = h.hand_proxy(&start);
    let mut center = from;
    center.lerp(&h.hand_proxy(&goal), 0.62);
    let radius = from.distance_to(&center) * 0.82;
    let initial = h.primary_error_at(&start, &request);
    let mut e = env(2, move |n, points, rows| {
        let first = usize::from(n.is_multiple_of(2));
        for (slot, which) in [first, 1 - first].into_iter().enumerate() {
            if which == 0 {
                let (d, normal) = sphere_row(&points[HAND_PROXY].position, &center, radius);
                set_row(&mut rows[slot], 0, HAND_PROXY, true, d, normal);
            } else {
                set_row(
                    &mut rows[slot],
                    1,
                    HAND_PROXY + 1,
                    false,
                    f64::INFINITY,
                    Vec3::default(),
                );
            }
        }
    });
    let out = h.plan(&request, &start, &full_bounds(), &mut e);
    assert_eq!(out.status, ArmPathStatus::Progress);
    assert!(out.position_error < initial);
    assert_eq!(out.max_violation, 0.0);
    assert!(out.environment_batches <= 96);
    let mut keys: Vec<_> = out.clearances.iter().map(|r| r.key).collect();
    keys.sort();
    assert_eq!(keys, [Some(0), Some(1)]);
    assert!(
        !out.clearances
            .iter()
            .find(|r| r.key == Some(1))
            .unwrap()
            .valid
    );
    for sample in 0..=1024 {
        let q = chord(&start, &out.q, sample as f64 / 1024.0);
        assert!(h.hand_proxy(&q).distance_to(&center) - radius >= -1e-9);
    }
}

#[test]
fn never_returns_a_safe_polyline_whose_original_start_chord_cuts_a_sphere() {
    let mut h = Fixture::base();
    let start = [0.08, 0.48, -0.04, 0.58, 0.01, 0.02, 0.0];
    let goal = [0.95, 1.18, -0.4, 1.25, 0.45, 0.23, -0.13];
    let request = h.request_at(&goal);
    let mut center = h.hand_proxy(&start);
    center
        .lerp(&h.hand_proxy(&goal), 0.35)
        .add(&Vec3::new(0.0, 0.03, 0.0));
    let radius = 0.19814247673641228;
    let out = h.plan(
        &request,
        &start,
        &full_bounds(),
        &mut sphere(HAND_PROXY, center, radius),
    );
    assert_eq!(out.max_violation, 0.0);
    for sample in 0..=2048 {
        let q = chord(&start, &out.q, sample as f64 / 2048.0);
        assert!(h.hand_proxy(&q).distance_to(&center) - radius >= -1e-9);
    }
}

#[test]
fn allocates_nothing_while_planning_once_the_rows_are_laid_out() {
    // A second call at the same row count reuses every buffer; only `prepareRows` allocates.
    let mut h = Fixture::base();
    let start = [0.05, 0.54, 0.08, 0.62, 0.02, 0.04, 0.0];
    let request = h.request_at(&[0.72, 0.92, 0.32, 1.04, 0.24, 0.19, -0.08]);
    let mut out = h.out(1);
    let mut e = safe_env(1.0);
    h.solver.plan(
        &request,
        &start,
        &h.context,
        &full_bounds(),
        &mut e,
        &mut out,
    );
    let before = (
        h.solver.qp_a.as_ptr(),
        h.solver.point_jacobian.as_ptr(),
        h.solver.query_rows.as_ptr(),
    );
    h.solver.plan(
        &request,
        &start,
        &h.context,
        &full_bounds(),
        &mut e,
        &mut out,
    );
    let after = (
        h.solver.qp_a.as_ptr(),
        h.solver.point_jacobian.as_ptr(),
        h.solver.query_rows.as_ptr(),
    );
    assert_eq!(before, after);
    assert_eq!(h.solver.trace.row_layouts, 1);
}
