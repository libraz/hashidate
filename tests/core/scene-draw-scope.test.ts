import * as THREE from 'three';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { SceneGraph } from '@/core/scene';
import { must } from '../helpers/must';
import { buildRig } from '../helpers/scene';

/**
 * `SceneGraph#drawScope`: inside it the root takes one forced update, run by the refresher in
 * place of the core's full pass, and each skeleton one `update`.
 */

const graphs: SceneGraph[] = [];

afterEach(() => {
  for (const graph of graphs.splice(0)) graph.dispose();
});

function mount() {
  const rig = buildRig();
  const scene = new THREE.Scene();
  scene.add(rig.root);
  const graph = SceneGraph.of(rig.root);
  graphs.push(graph);
  rig.root.updateMatrixWorld(true);
  const skeleton = must(rig.meshes.get('Body'), 'Body').skeleton;
  skeleton.computeBoneTexture();
  const head = must(rig.bones.get('Head'), 'Head');
  const hips = must(rig.bones.get('Hips'), 'Hips');
  return { root: rig.root, graph, skeleton, head, hips };
}

const copy = (m: THREE.Matrix4) => Array.from(m.elements);

describe('SceneGraph#drawScope', () => {
  it('runs the refresher for the first forced root update and nothing for later unforced ones', () => {
    const { root, graph } = mount();
    root.position.x += 0.5;
    const stale = copy(root.matrixWorld);
    const refresh = vi.fn();
    expect(graph.drawing).toBe(false);
    graph.drawScope(refresh, () => {
      expect(graph.drawing).toBe(true);
      root.updateMatrixWorld(true);
      root.updateMatrixWorld();
      root.updateMatrixWorld(false);
    });
    expect(refresh).toHaveBeenCalledTimes(1);
    // The core's pass did not run: the moved root is still where it was.
    expect(copy(root.matrixWorld)).toEqual(stale);
    expect(graph.drawing).toBe(false);
    root.updateMatrixWorld();
    expect(copy(root.matrixWorld)).not.toEqual(stale);
  });

  it('requires the first root update to be forced', () => {
    const { root, graph } = mount();
    const refresh = vi.fn();
    expect(() => graph.drawScope(refresh, () => root.updateMatrixWorld())).toThrow();
    expect(refresh).not.toHaveBeenCalled();
    expect(graph.drawing).toBe(false);
  });

  it('throws on a second forced root update', () => {
    const { root, graph } = mount();
    const refresh = vi.fn();
    expect(() =>
      graph.drawScope(refresh, () => {
        root.updateMatrixWorld(true);
        root.updateMatrixWorld(true);
      }),
    ).toThrow();
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it('passes the updates of every other node through', () => {
    const { graph, head } = mount();
    graph.drawScope(vi.fn(), () => {
      const before = copy(head.matrixWorld);
      head.position.y += 0.01;
      head.updateMatrixWorld(true);
      const moved = copy(head.matrixWorld);
      expect(moved).not.toEqual(before);
      head.position.y += 0.01;
      head.updateWorldMatrix(false, true);
      expect(copy(head.matrixWorld)).not.toEqual(moved);
    });
  });

  it('updates each skeleton once per scope and flags its bone texture once', () => {
    const { graph, skeleton, head } = mount();
    const texture = must(skeleton.boneTexture, 'bone texture');
    const version = texture.version;
    const turn = new THREE.Quaternion().setFromAxisAngle(new THREE.Vector3(1, 0, 0), 0.3);
    let first: number[] = [];
    graph.drawScope(vi.fn(), () => {
      skeleton.update();
      first = Array.from(must(skeleton.boneMatrices, 'bone matrices'));
      head.quaternion.multiply(turn);
      head.updateMatrixWorld(true);
      skeleton.update();
      expect(Array.from(must(skeleton.boneMatrices, 'bone matrices'))).toEqual(first);
    });
    expect(texture.version).toBe(version + 1);
    graph.drawScope(vi.fn(), () => {
      skeleton.update();
      skeleton.update();
    });
    expect(texture.version).toBe(version + 2);
    expect(Array.from(must(skeleton.boneMatrices, 'bone matrices'))).not.toEqual(first);
    skeleton.update();
    skeleton.update();
    expect(texture.version).toBe(version + 4);
  });

  it('closes when the draw throws', () => {
    const { root, graph } = mount();
    expect(() =>
      graph.drawScope(vi.fn(), () => {
        throw new Error('draw failed');
      }),
    ).toThrow('draw failed');
    expect(graph.drawing).toBe(false);
    const refresh = vi.fn();
    graph.drawScope(refresh, () => root.updateMatrixWorld(true));
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it('hides the subtrees with nothing to draw for the scope only', () => {
    const { root, graph, head, hips } = mount();
    const scene = must(root.parent, 'scene');
    const meshes = root.children.filter((c) => (c as THREE.Mesh).isMesh);
    expect(meshes.length).toBeGreaterThan(0);
    let inside: boolean[] = [];
    graph.drawScope(vi.fn(), () => {
      inside = [hips.visible, head.visible, root.visible, ...meshes.map((m) => m.visible)];
    });
    // Hips carries only bones: hidden as one subtree, its descendants left as they were.
    expect(inside).toEqual([false, true, true, ...meshes.map(() => true)]);
    expect([hips.visible, head.visible]).toEqual([true, true]);
    // What three would draw inside the scope is what it draws outside it.
    const drawn = (): THREE.Object3D[] => {
      const out: THREE.Object3D[] = [];
      scene.traverseVisible((o) => {
        if ((o as THREE.Mesh).isMesh) out.push(o);
      });
      return out;
    };
    let during: THREE.Object3D[] = [];
    graph.drawScope(vi.fn(), () => {
      during = drawn();
    });
    expect(during).toEqual(drawn());
  });

  it('keeps a node hidden by its owner hidden, and re-reads the tree after a leaf is added', () => {
    const { graph, head, hips } = mount();
    hips.visible = false;
    graph.drawScope(vi.fn(), () => {});
    expect(hips.visible).toBe(false);
    hips.visible = true;

    const hat = new THREE.Mesh(new THREE.BufferGeometry(), new THREE.MeshBasicMaterial());
    head.add(hat);
    let seen: boolean[] = [];
    graph.drawScope(vi.fn(), () => {
      seen = [hips.visible, head.visible, hat.visible];
    });
    expect(seen).toEqual([true, true, true]);
    head.remove(hat);
    graph.drawScope(vi.fn(), () => {
      seen = [hips.visible];
    });
    expect(seen).toEqual([false]);
  });

  it('does not nest', () => {
    const { graph } = mount();
    expect(() => graph.drawScope(vi.fn(), () => graph.drawScope(vi.fn(), () => {}))).toThrow();
    expect(graph.drawing).toBe(false);
  });
});
