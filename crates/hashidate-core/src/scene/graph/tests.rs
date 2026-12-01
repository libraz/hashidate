use super::*;

const AUTO: u8 = flag::MATRIX_AUTO_UPDATE | flag::MATRIX_WORLD_AUTO_UPDATE;

fn translation(x: f64, y: f64, z: f64) -> Mat4 {
    let mut m = Mat4::default();
    m.make_translation(x, y, z);
    m
}

/// A record at `position` with the identity rotation, unit scale and the given matrices.
fn record(position: [f64; 3], matrix: &Mat4, world: &Mat4) -> [f64; RECORD] {
    let mut r = [0.0; RECORD];
    r[R_POSITION..R_POSITION + 3].copy_from_slice(&position);
    r[R_QUATERNION + 3] = 1.0;
    r[R_SCALE..R_SCALE + 3].copy_from_slice(&[1.0, 1.0, 1.0]);
    r[R_MATRIX..R_MATRIX + 16].copy_from_slice(&matrix.elements);
    r[R_MATRIX_WORLD..R_MATRIX_WORLD + 16].copy_from_slice(&world.elements);
    r
}

fn sentinel(k: f64) -> Mat4 {
    translation(100.0 * k, -7.0 * k, 3.0 * k)
}

/// A graph of `parents.len()` nodes at `position (i + 1, 0, 0)`, each matrix and world the
/// sentinel of its index, built with the given flags.
fn graph(parents: &[u32], flags: &[u8]) -> Graph {
    let mut g = Graph::new(Shape {
        nodes: parents.len(),
        ..Shape::default()
    });
    for (i, (&p, &f)) in parents.iter().zip(flags).enumerate() {
        let s = sentinel(i as f64 + 1.0);
        g.push_node(p, f, &record([i as f64 + 1.0, 0.0, 0.0], &s, &s));
    }
    g.build();
    g
}

fn world(g: &Graph, i: usize) -> Mat4 {
    mat4(&g.matrix_world, i)
}

fn local(g: &Graph, i: usize) -> Mat4 {
    mat4(&g.matrix, i)
}

fn product(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut m = Mat4::default();
    m.multiply_matrices(a, b);
    m
}

fn needs_update(g: &Graph, i: usize) -> bool {
    g.flags[i] & flag::MATRIX_WORLD_NEEDS_UPDATE != 0
}

fn bits(m: &Mat4) -> [u64; 16] {
    m.elements.map(f64::to_bits)
}

fn set_ancestor(g: &mut Graph, k: usize, position: [f64; 3], world: &Mat4, flags: u8) {
    let r = record(position, &sentinel(50.0 + k as f64), world);
    g.ancestors[RECORD * k..RECORD * (k + 1)].copy_from_slice(&r);
    g.ancestor_flags[k] = flags;
}

#[test]
fn children_follow_traverse_order() {
    // 0 ─ 1 ─ 2
    //  │   └ 3
    //  └ 4
    let g = graph(&[NO_NODE, 0, 1, 1, 0], &[AUTO; 5]);
    assert_eq!(g.child_offsets, [0, 2, 4, 4, 4, 4]);
    assert_eq!(g.children, [1, 4, 2, 3]);
}

#[test]
#[should_panic(expected = "out of traverse order")]
fn a_parent_off_the_current_path_traps() {
    graph(&[NO_NODE, 0, 1, 0, 2], &[AUTO; 5]);
}

#[test]
fn needs_changed_reports_only_the_nodes_that_differ_from_what_was_seen() {
    let mut g = graph(&[NO_NODE, 0, 0], &[AUTO; 3]);
    // A pass sets and clears every node's bit: each is listed once, none differs.
    g.update_matrix_world(0, false);
    assert_eq!(g.needs_changed[0], 3);
    assert_eq!(g.take_needs_changed(), 0);
    assert_eq!(g.needs_changed[0], 0);
    g.update_matrix(2);
    g.update_matrix(2);
    assert_eq!(g.needs_changed[0], 1);
    assert_eq!(g.take_needs_changed(), 1);
    assert_eq!(g.needs_changed[1], 2);
    assert!(needs_update(&g, 2));
    // Clearing it again is a change from the value last reported.
    g.update_world_matrix(2, false, false, false);
    assert_eq!(g.take_needs_changed(), 1);
    assert_eq!(g.needs_changed[1], 2);
    assert!(!needs_update(&g, 2));
    assert_eq!(g.take_needs_changed(), 0);
}

#[test]
fn update_matrix_world_forces_below_an_updated_node() {
    // three: the root composes, so it and every descendant are recomputed with force = true,
    // including a child whose matrix is frozen and whose world was not dirty.
    let frozen = flag::MATRIX_WORLD_AUTO_UPDATE;
    let mut g = graph(&[NO_NODE, 0, 1, 0], &[AUTO, frozen, AUTO, frozen]);
    g.update_matrix_world(0, false);
    let root = translation(1.0, 0.0, 0.0);
    assert_eq!(local(&g, 0), root);
    assert_eq!(world(&g, 0), root);
    assert_eq!(local(&g, 1), sentinel(2.0));
    let w1 = product(&root, &sentinel(2.0));
    assert_eq!(world(&g, 1), w1);
    assert_eq!(world(&g, 2), product(&w1, &translation(3.0, 0.0, 0.0)));
    assert_eq!(world(&g, 3), product(&root, &sentinel(4.0)));
    assert!((0..4).all(|i| !needs_update(&g, i)));
}

#[test]
fn update_matrix_world_without_force_reads_a_stale_parent() {
    // three: neither the root nor node 1 is dirty, so both keep their world matrices and node
    // 2, which composes, multiplies node 1's stale world.
    let frozen = flag::MATRIX_WORLD_AUTO_UPDATE;
    let mut g = graph(&[NO_NODE, 0, 1], &[frozen, frozen, AUTO]);
    g.update_matrix_world(0, false);
    assert_eq!(world(&g, 0), sentinel(1.0));
    assert_eq!(world(&g, 1), sentinel(2.0));
    assert_eq!(
        world(&g, 2),
        product(&sentinel(2.0), &translation(3.0, 0.0, 0.0))
    );

    g.update_matrix_world(0, true);
    assert_eq!(world(&g, 0), sentinel(1.0));
    assert_eq!(world(&g, 1), product(&sentinel(1.0), &sentinel(2.0)));
}

#[test]
fn a_dirty_frozen_node_recomputes_and_forces_its_children() {
    let frozen = flag::MATRIX_WORLD_AUTO_UPDATE;
    let dirty = frozen | flag::MATRIX_WORLD_NEEDS_UPDATE;
    let mut g = graph(&[NO_NODE, 0, 1], &[frozen, dirty, frozen]);
    g.update_matrix_world(0, false);
    let w1 = product(&sentinel(1.0), &sentinel(2.0));
    assert_eq!(world(&g, 1), w1);
    assert_eq!(world(&g, 2), product(&w1, &sentinel(3.0)));
    assert!(!needs_update(&g, 1));
}

#[test]
fn matrix_world_auto_update_off_keeps_the_world_but_clears_the_flag() {
    // three: the node composes and clears matrixWorldNeedsUpdate without writing its world,
    // and still hands force = true on, so its child multiplies the untouched world.
    let mut g = graph(&[NO_NODE, 0, 1], &[AUTO, flag::MATRIX_AUTO_UPDATE, AUTO]);
    g.update_matrix_world(0, false);
    assert_eq!(local(&g, 1), translation(2.0, 0.0, 0.0));
    assert_eq!(world(&g, 1), sentinel(2.0));
    assert!(!needs_update(&g, 1));
    assert_eq!(
        world(&g, 2),
        product(&sentinel(2.0), &translation(3.0, 0.0, 0.0))
    );
}

#[test]
fn update_matrix_applies_the_pivot_and_marks_the_world_dirty() {
    let mut g = graph(&[NO_NODE], &[0]);
    let h = std::f64::consts::FRAC_1_SQRT_2;
    g.quaternion[..4].copy_from_slice(&[0.0, 0.0, h, h]);
    g.position[..3].copy_from_slice(&[0.0, 0.0, 0.0]);
    g.update_matrix(0);
    let unpivoted = local(&g, 0);
    assert!(needs_update(&g, 0));

    // A quarter turn about z around (1, 0, 0) moves the origin to (1, -1, 0).
    g.pivot[..3].copy_from_slice(&[1.0, 0.0, 0.0]);
    g.update_matrix(0);
    assert_eq!(local(&g, 0), unpivoted, "pivot is ignored without the flag");
    g.flags[0] |= flag::PIVOT;
    g.update_matrix(0);
    let m = local(&g, 0);
    assert!((m.elements[12] - 1.0).abs() < 1e-15);
    assert!((m.elements[13] + 1.0).abs() < 1e-15);
    assert_eq!(m.elements[14], 0.0);
    assert_eq!(m.elements[..12], unpivoted.elements[..12]);
}

/// A lone root whose frozen dirty matrix holds -0 at the x translation and +Inf at m11.
fn signed_root() -> Graph {
    let mut m = Mat4::default();
    m.elements[12] = -0.0;
    m.elements[0] = f64::INFINITY;
    let mut g = Graph::new(Shape {
        nodes: 1,
        ..Shape::default()
    });
    let flags = flag::MATRIX_WORLD_AUTO_UPDATE | flag::MATRIX_WORLD_NEEDS_UPDATE;
    g.push_node(NO_NODE, flags, &record([0.0; 3], &m, &Mat4::default()));
    g.build();
    g
}

#[test]
fn a_parentless_root_copies_its_matrix() {
    let mut g = signed_root();
    g.update_matrix_world(0, false);
    assert_eq!(bits(&world(&g, 0)), bits(&local(&g, 0)));
    assert!(world(&g, 0).elements[12].is_sign_negative());
    assert_eq!(world(&g, 0).elements[1], 0.0);
}

#[test]
fn a_root_under_an_ancestor_multiplies_even_by_the_identity() {
    // three's multiply branch: 1 * -0 + 0 * 0 + … is +0, and 0 * Inf is NaN.
    let mut g = signed_root();
    set_ancestor(&mut g, 0, [0.0; 3], &Mat4::default(), AUTO);
    g.set_ancestors(1);
    g.update_matrix_world(0, false);
    let w = world(&g, 0);
    assert_eq!(w.elements[12].to_bits(), 0);
    assert_eq!(w.elements[0], f64::INFINITY);
    assert!(w.elements[1].is_nan());
}

#[test]
fn update_matrix_world_reads_the_nearest_ancestor_and_leaves_the_chain_stale() {
    let mut g = graph(&[NO_NODE, 0], &[AUTO, AUTO]);
    set_ancestor(&mut g, 0, [9.0, 0.0, 0.0], &sentinel(20.0), AUTO);
    set_ancestor(&mut g, 1, [8.0, 0.0, 0.0], &sentinel(21.0), AUTO);
    g.set_ancestors(2);
    let before = g.ancestors.clone();
    g.update_matrix_world(0, false);
    assert_eq!(
        world(&g, 0),
        product(&sentinel(20.0), &translation(1.0, 0.0, 0.0))
    );
    assert_eq!(g.ancestors, before);
    assert_eq!(g.ancestor_flags[..2], [AUTO, AUTO]);
}

#[test]
fn update_world_matrix_climbs_into_the_ancestors() {
    // three: updateWorldMatrix(true, false) on node 1 updates the top ancestor (parentless,
    // copy), then the root's parent, then the root, then node 1; node 2 is not visited.
    let mut g = graph(&[NO_NODE, 0, 1], &[AUTO; 3]);
    let dirty_frozen = flag::MATRIX_WORLD_AUTO_UPDATE | flag::MATRIX_WORLD_NEEDS_UPDATE;
    set_ancestor(&mut g, 0, [5.0, 0.0, 0.0], &sentinel(20.0), AUTO);
    set_ancestor(&mut g, 1, [6.0, 0.0, 0.0], &sentinel(21.0), dirty_frozen);
    g.set_ancestors(2);
    g.update_world_matrix(1, true, false, false);

    let top_matrix = sentinel(51.0);
    let top = &g.ancestors[RECORD..2 * RECORD];
    assert_eq!(
        record_mat4(top, R_MATRIX),
        top_matrix,
        "frozen top keeps its matrix"
    );
    assert_eq!(
        record_mat4(top, R_MATRIX_WORLD),
        top_matrix,
        "parentless top copies"
    );
    let a0 = &g.ancestors[..RECORD];
    let a0_matrix = translation(5.0, 0.0, 0.0);
    assert_eq!(record_mat4(a0, R_MATRIX), a0_matrix);
    let a0_world = product(&top_matrix, &a0_matrix);
    assert_eq!(record_mat4(a0, R_MATRIX_WORLD), a0_world);
    assert_eq!(
        g.ancestor_flags[..2],
        [AUTO, flag::MATRIX_WORLD_AUTO_UPDATE]
    );

    let w0 = product(&a0_world, &translation(1.0, 0.0, 0.0));
    assert_eq!(world(&g, 0), w0);
    assert_eq!(world(&g, 1), product(&w0, &translation(2.0, 0.0, 0.0)));
    assert_eq!(world(&g, 2), sentinel(3.0));
}

#[test]
fn a_clean_frozen_ancestor_is_not_recomputed_on_the_climb() {
    let mut g = graph(&[NO_NODE], &[AUTO]);
    set_ancestor(
        &mut g,
        0,
        [5.0, 0.0, 0.0],
        &sentinel(20.0),
        flag::MATRIX_WORLD_AUTO_UPDATE,
    );
    g.set_ancestors(1);
    g.update_world_matrix(0, true, false, false);
    assert_eq!(record_mat4(&g.ancestors, R_MATRIX_WORLD), sentinel(20.0));
    assert_eq!(
        world(&g, 0),
        product(&sentinel(20.0), &translation(1.0, 0.0, 0.0))
    );
}

#[test]
fn update_world_matrix_reaches_children_only_when_asked() {
    let frozen = flag::MATRIX_WORLD_AUTO_UPDATE;
    let mut g = graph(&[NO_NODE, 0, 1], &[frozen, frozen, frozen]);
    g.update_world_matrix(0, false, false, true);
    assert_eq!(world(&g, 1), sentinel(2.0));

    // force reaches the grandchild through a clean frozen child.
    g.update_world_matrix(0, false, true, true);
    let w1 = product(&sentinel(1.0), &sentinel(2.0));
    assert_eq!(world(&g, 1), w1);
    assert_eq!(world(&g, 2), product(&w1, &sentinel(3.0)));
}

/// Root → attached mesh → child, and a detached mesh under the root.
fn skinned() -> Graph {
    let mesh = AUTO | flag::SKINNED;
    let mut g = Graph::new(Shape {
        nodes: 4,
        meshes: 2,
        ..Shape::default()
    });
    for (i, (p, f)) in [
        (NO_NODE, AUTO),
        (0, mesh),
        (1, AUTO),
        (0, mesh | flag::DETACHED),
    ]
    .into_iter()
    .enumerate()
    {
        let s = sentinel(i as f64 + 1.0);
        g.push_node(p, f, &record([i as f64 + 1.0, 2.0, 0.0], &s, &s));
    }
    g.push_mesh(1, &sentinel(30.0), &sentinel(31.0));
    g.push_mesh(3, &translation(0.0, 4.0, 0.0), &sentinel(33.0));
    g.build();
    g
}

fn bind_inverse(g: &Graph, m: usize) -> Mat4 {
    mat4(&g.bind_matrix_inverse, m)
}

fn inverse(m: &Mat4) -> Mat4 {
    let mut m = *m;
    m.invert();
    m
}

#[test]
fn bind_matrix_inverse_is_left_alone_off_the_update_matrix_world_path() {
    let mut g = skinned();
    g.update_matrix(1);
    g.update_world_matrix(2, true, false, false);
    g.update_world_matrix(0, false, true, true);
    assert_eq!(bind_inverse(&g, 0), sentinel(31.0));
    assert_eq!(bind_inverse(&g, 1), sentinel(33.0));
}

#[test]
fn update_matrix_world_rebuilds_bind_matrix_inverse_by_bind_mode() {
    let mut g = skinned();
    g.update_matrix_world(0, false);
    assert_eq!(bind_inverse(&g, 0), inverse(&world(&g, 1)));
    assert_eq!(bind_inverse(&g, 1), inverse(&translation(0.0, 4.0, 0.0)));

    // Entered at the mesh itself, the override still runs.
    let mut g = skinned();
    g.update_matrix_world(1, false);
    assert_eq!(bind_inverse(&g, 0), inverse(&world(&g, 1)));
    assert_eq!(bind_inverse(&g, 1), sentinel(33.0));
}

#[test]
fn skeleton_update_rounds_to_f32_and_multiplies_missing_bones_by_the_identity() {
    let mut g = Graph::new(Shape {
        nodes: 1,
        skeletons: 2,
        bones: 2,
        ..Shape::default()
    });
    // 1 + 2^-24 and 1 + 3 * 2^-24 sit halfway between f32 neighbours and round to even.
    let mut w = translation(0.1, 1.0 + 2f64.powi(-24), 1.0 + 3.0 * 2f64.powi(-24));
    w.elements[0] = 2.0;
    g.push_node(NO_NODE, 0, &record([0.0; 3], &w, &w));
    let mut odd = Mat4::default();
    odd.elements[12] = -0.0;
    odd.elements[0] = f64::INFINITY;
    assert_eq!(g.push_skeleton(), 0);
    assert_eq!(g.push_bone(0, &Mat4::default()), 0);
    assert_eq!(g.push_bone(NO_NODE, &odd), 1);
    assert_eq!(g.push_skeleton(), 1);
    g.build();
    g.skeleton_update(1);
    g.skeleton_update(0);

    let b0 = &g.bone_matrices[..16];
    assert_eq!(b0[0], 2.0);
    assert_eq!(b0[12].to_bits(), 0.1f32.to_bits());
    assert_eq!(b0[13], 1.0);
    assert_eq!(b0[14], 1.0 + 2f32.powi(-22));

    // identity × boneInverse, not boneInverse itself: -0 becomes +0 and 0 * Inf is NaN.
    let b1 = &g.bone_matrices[16..];
    assert_eq!(b1[12].to_bits(), 0);
    assert_eq!(b1[0], f32::INFINITY);
    assert!(b1[1].is_nan());
    assert_eq!(b1[5], 1.0);
}

#[test]
fn the_force_byte_records_what_each_pass_handed_plain_children() {
    let frozen = flag::MATRIX_WORLD_AUTO_UPDATE;
    let mut g = graph(&[NO_NODE, 0, 1, 0], &[frozen, frozen, AUTO, frozen]);
    for i in [0, 1, 2] {
        g.set_plain_children(i, true);
    }
    g.update_matrix_world(0, false);
    assert_eq!(
        g.force,
        [force::FALSE, force::FALSE, force::TRUE, force::UNVISITED]
    );

    // A climb iterates no children, and the pass starts by clearing every byte.
    g.update_world_matrix(2, true, false, false);
    assert_eq!(g.force, [force::UNVISITED; 4]);

    g.update_world_matrix(1, false, true, true);
    assert_eq!(
        g.force,
        [force::UNVISITED, force::TRUE, force::TRUE, force::UNVISITED]
    );

    g.set_plain_children(1, false);
    assert_eq!(g.flags[1] & flag::PLAIN_CHILDREN, 0);
    g.update_matrix_world(0, true);
    assert_eq!(
        g.force,
        [force::TRUE, force::UNVISITED, force::TRUE, force::UNVISITED]
    );
}

fn empty() -> Graph {
    let mut g = Graph::new(Shape::default());
    g.build();
    g
}

#[test]
fn a_dependent_freed_after_its_graph_frees_silently() {
    let mut scenes = Registry::new();
    let h = scenes.insert(empty());
    assert_ne!(h, 0);
    scenes.retain(h);
    scenes.free_orphan(h);
    scenes.release(h);

    // The slot is reused under a new generation; the stale release leaves it alone.
    let h2 = scenes.insert(empty());
    assert_eq!(h2 & SLOT_MASK, h & SLOT_MASK);
    assert_ne!(h2, h);
    scenes.retain(h2);
    scenes.release(h);
    assert_eq!(scenes.dependents(h2), 1);
    scenes.release(h2);
    scenes.free(h2);
}

#[test]
#[should_panic(expected = "freed with 1 dependents")]
fn freeing_a_graph_with_live_dependents_traps() {
    let mut scenes = Registry::new();
    let h = scenes.insert(empty());
    scenes.retain(h);
    scenes.free(h);
}

#[test]
#[should_panic(expected = "is not live")]
fn a_freed_handle_is_not_live() {
    let mut scenes = Registry::new();
    let h = scenes.insert(empty());
    scenes.free(h);
    scenes.get(h);
}
