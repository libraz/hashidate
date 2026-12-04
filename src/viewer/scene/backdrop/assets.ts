import * as THREE from 'three';
import { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';
import { clockDial } from './clock-finish';
import { ClockHands } from './clock-hands';
import { linenMaterial, timberMaterial } from './finishes';
import { contactShadow, type TextureBin } from './textures';

// These URLs are source imports rather than paths under `public/`: Vite then
// serves them even when the development server was already running before a
// model was added, and fingerprints them in production builds.
const BED_URL = new URL('./assets/gothic-bed.glb', import.meta.url).href;
const COMMODE_URL = new URL('./assets/gothic-commode.glb', import.meta.url).href;
const SOFA_URL = new URL('./assets/sofa.glb', import.meta.url).href;
const PILLOWS_URL = new URL('./assets/pillows.glb', import.meta.url).href;
const PLANT_URL = new URL('./assets/potted-plant.glb', import.meta.url).href;
const TABLE_URL = new URL('./assets/round-table.glb', import.meta.url).href;
const TEA_SET_URL = new URL('./assets/tea-set.glb', import.meta.url).href;
const VASE_URL = new URL('./assets/vase-tall.glb', import.meta.url).href;
const JUG_URL = new URL('./assets/vase-jug.glb', import.meta.url).href;
const BEDSIDE_URL = new URL('./assets/bedside-table.glb', import.meta.url).href;
const ALARM_CLOCK_URL = new URL('./assets/alarm-clock.glb', import.meta.url).href;
const SUCCULENT_URL = new URL('./assets/succulent.glb', import.meta.url).href;
const BOOKS_URL = new URL('./assets/books-stack.glb', import.meta.url).href;
const FRAME_BLACK_URL = new URL('./assets/hanging-frame-black.glb', import.meta.url).href;
const FRAME_WHITE_URL = new URL('./assets/hanging-frame-white.glb', import.meta.url).href;
const PHOTO_URL = new URL('./assets/photo-frame.glb', import.meta.url).href;
const WALL_CLOCK_URL = new URL('./assets/wall-clock.glb', import.meta.url).href;
const BASKET_URL = new URL('./assets/wicker-basket.glb', import.meta.url).href;

interface FurnitureSpec {
  url: string;
  position: readonly [number, number, number];
  rotationY: number;
  scale?: number;
  /** Replacement for the scanned picture, retaining the frame and glazing. */
  artwork?: string;
  rotationZ?: number;
  clock?: boolean;
  /** A material finish that needs the imported mesh's connected components. */
  finishKind?: 'bed' | 'sofa' | 'pillows';
  /**
   * Repaint in one flat colour. The large pieces take this so the bedroom
   * stays white whatever the source was; small things keep their own scans,
   * because a teapot or a clock face reads as an object through its texture.
   */
  finish?: { color: number; roughness: number };
  /**
   * Width and depth of a soft dark patch on the floor beneath the piece. The
   * back of the room is out of the key's reach, so nothing there casts a shadow
   * and a basket or a pot hovers without one.
   */
  contact?: readonly [number, number];
}

/**
 * Furniture reflection strength as a fraction of the room's own
 * `environmentIntensity`, so a night room dims the furniture with its walls.
 */
const FURNITURE_REFLECTION = 0.7;

/** The top of the commode at its 62% scale. */
const COMMODE_TOP = 0.751;

const FURNITURE: readonly FurnitureSpec[] = [
  {
    url: BED_URL,
    // Headboard on the back wall, in the left corner. Side-on to the camera its
    // foot post stood a pace from the avatar and filled the left of a bust shot.
    position: [-1.86, 0, -1.3],
    rotationY: 0,
    finishKind: 'bed',
  },
  {
    url: COMMODE_URL,
    // The source is a 1.21 m high commode, too tall beside the avatar.  At
    // 62% it becomes a 75 cm chest; its scaled 0.36 m depth and 0.74 m width
    // still meet both walls with a 10 mm shadow reveal.
    position: [2.22, 0, -2.21],
    rotationY: 0,
    scale: 0.62,
    finish: { color: 0xfaf8f4, roughness: 0.48 },
  },
  {
    url: SOFA_URL,
    position: [-2.18, 0, 0.7],
    rotationY: Math.PI / 2,
    finishKind: 'sofa',
  },
  {
    url: PILLOWS_URL,
    // The pillow asset's pivot is at its own middle, not at its base.  The
    // bed's mattress is about 0.5 m from the floor, so adding half the pillow
    // thickness seats it on the duvet instead of hanging above it.
    position: [-1.93, 0.46, -1.75],
    rotationY: 0,
    finishKind: 'pillows',
  },
  // Two hanging frames above the shelf, backs flat on the wall and centres
  // level. A standing frame pushed into the wall leaned, and hung its print askew.
  // Small and low: the full shot sees the back wall only up to about 1.75 m.
  {
    url: FRAME_BLACK_URL,
    position: [-0.95, 1.608, -2.399],
    rotationY: 0,
    scale: 0.4,
    artwork: '/textures/print-flowers.jpg',
  },
  {
    url: FRAME_WHITE_URL,
    position: [-0.55, 1.621, -2.399],
    rotationY: 0,
    scale: 0.45,
    artwork: '/textures/print-seaside.jpg',
  },
  // Poly Haven CC0 props from here down, at their scanned scale unless noted.
  {
    // A 1.3 m plant in the gap between the curtain and the commode. It breaks
    // the run of bare wall right of the window, which the full shot shows.
    url: PLANT_URL,
    position: [1.62, 0, -1.62],
    rotationY: 0.7,
    contact: [0.62, 0.62],
  },
  {
    // A 1.3 m coffee table, taken down to a 78 cm, 29 cm high low table in
    // front of the sofa.
    url: TABLE_URL,
    position: [-1.35, 0, 0.7],
    rotationY: 0,
    scale: 0.6,
  },
  {
    url: TEA_SET_URL,
    position: [-1.35, 0.294, 0.7],
    rotationY: 1.25,
    scale: 0.55,
  },
  {
    url: VASE_URL,
    position: [2.4, COMMODE_TOP, -2.24],
    rotationY: 0,
    scale: 0.8,
  },
  {
    url: PHOTO_URL,
    position: [1.98, COMMODE_TOP, -2.26],
    rotationY: -Math.PI / 2 + 0.35,
  },
  {
    url: WALL_CLOCK_URL,
    position: [1.86, 1.74, -2.4],
    rotationY: 0,
    scale: 0.9,
    clock: true,
  },
  {
    // A 19 cm succulent at the free end of the wall shelf.
    url: SUCCULENT_URL,
    position: [-0.45, 1.113, -2.28],
    rotationY: 0.4,
    scale: 0.7,
  },
  {
    // Three volumes lying flat on the commode; `rotationZ` turns the upright
    // set onto its covers, and the lift is half the lowest book's thickness.
    url: BOOKS_URL,
    position: [2.3, COMMODE_TOP + 0.019, -2.12],
    rotationY: 0,
    rotationZ: Math.PI / 2,
  },
  {
    // A 55 cm bedside table under the wall shelf, painted with the bed.
    url: BEDSIDE_URL,
    position: [-0.75, 0, -2.165],
    rotationY: 0,
    finish: { color: 0xfaf8f4, roughness: 0.48 },
    contact: [0.66, 0.56],
  },
  {
    url: ALARM_CLOCK_URL,
    position: [-0.86, 0.548, -2.14],
    rotationY: 0,
  },
  {
    // On the sill, right of the procedural plant, clear of the curtain.
    url: JUG_URL,
    position: [1.16, 0.86, -2.33],
    rotationY: 0.4,
    scale: 0.55,
  },
  {
    // Against the wall under the sill, where a basket is kept, not mid-floor.
    url: BASKET_URL,
    position: [1.15, 0, -2.12],
    rotationY: -0.1,
    contact: [0.52, 0.44],
  },
];

/**
 * Imported furniture shared by every weather pattern.
 *
 * Patterns own their lights and disposable canvas textures; the furniture is
 * deliberately outside that lifecycle. Switching from rain to morning should
 * change the light over the same room, never fetch a new bedroom or leave a
 * late glTF response attached to an already-cleared backdrop.
 */
export class SceneryAssets {
  readonly root = new THREE.Group();
  /** PBR maps belong to the scenery, which outlives each weather pattern. */
  private readonly textures: TextureBin = [];
  private disposed = false;
  /** Loads start on the first `attach`, so a viewer that never shows a room fetches nothing. */
  private loading = false;
  private clock: ClockHands | null = null;
  private contact: THREE.Texture | null = null;
  /** The mounted room's `environmentIntensity`, which furniture reflections scale with. */
  private roomIntensity = 1;
  /** Every material holding the borrowed map, rescaled when the room changes. */
  private readonly reflective = new Set<THREE.MeshStandardMaterial>();

  constructor(private readonly environment: () => THREE.Texture | null = () => null) {
    this.root.name = 'shared-scenery';
  }

  attach(scene: THREE.Scene): void {
    if (this.disposed) return;
    if (!this.loading) {
      this.loading = true;
      const loader = new GLTFLoader();
      for (const spec of FURNITURE) this.load(loader, spec);
    }
    if (this.root.parent !== scene) scene.add(this.root);
  }

  /**
   * Follow the mounted room's environment strength.
   *
   * Three applies `scene.environmentIntensity` only to materials without an
   * `envMap` of their own, so furniture holding the borrowed map is scaled here.
   */
  setEnvironmentIntensity(intensity: number): void {
    this.roomIntensity = intensity;
    for (const material of this.reflective) {
      material.envMapIntensity = FURNITURE_REFLECTION * intensity;
    }
  }

  detach(scene: THREE.Scene): void {
    if (this.root.parent === scene) scene.remove(this.root);
  }

  /** Turn the wall clock to `now`, once it has loaded. */
  update(now: Date): void {
    this.clock?.set(now);
  }

  dispose(): void {
    this.disposed = true;
    this.clock = null;
    this.reflective.clear();
    this.root.removeFromParent();
    const materials = new Set<THREE.Material>();
    this.root.traverse((object) => {
      if (!(object instanceof THREE.Mesh)) return;
      object.geometry.dispose();
      for (const material of Array.isArray(object.material) ? object.material : [object.material]) {
        materials.add(material);
      }
    });
    for (const material of materials) release(material, this.textures);
    // Several furniture materials share map ownership through this bin. Each
    // map is released once after all materials have been disposed.
    for (const texture of new Set(this.textures)) texture.dispose();
    this.textures.length = 0;
    this.root.clear();
  }

  /**
   * Give the imported upholstery a finish without changing its geometry.
   *
   * The geometry-only exports omit source materials. The bed's disconnected
   * duvet is identified by its full extents; the sofa export supplies named
   * cloth and frame meshes separated along the source diffuse boundary.
   */
  private applyFurnitureFinish(
    scene: THREE.Object3D,
    kind: NonNullable<FurnitureSpec['finishKind']>,
  ): boolean {
    // These recipes depend on the known asset layout. An unfamiliar mesh
    // keeps the ordinary repaint instead of receiving a guessed cloth finish.
    const names: string[] = [];
    scene.traverse((object) => {
      if (object instanceof THREE.Mesh) names.push(object.name);
    });
    const expected =
      kind === 'bed'
        ? names.some((name) => name === 'GothicBed_01')
        : kind === 'sofa'
          ? names.some(
              (name) =>
                name === 'Sofa_01' || name === 'Sofa_01_upholstery' || name === 'Sofa_01_frame',
            )
          : names.some((name) => name.includes('throw_pillows_01'));
    if (!expected) return false;

    const original = new Set<THREE.Material>();
    scene.traverse((object) => {
      if (!(object instanceof THREE.Mesh)) return;
      for (const material of Array.isArray(object.material) ? object.material : [object.material]) {
        original.add(material);
      }
    });

    if (kind === 'bed') {
      // One authored UV unit on the duvet covers roughly 4.56 m of its
      // measured surface. With the Fabric036 scan calibrated to 0.25 m, this
      // is the repeat that keeps threads at the same scale as the curtains.
      const linen = this.withEnvironment(
        linenMaterial(this.textures, 0xf1d4dc, { width: 4.56, height: 4.56 }),
      );
      const ivory = this.withEnvironment(
        new THREE.MeshStandardMaterial({
          name: 'bed-frame-ivory-paint',
          color: 0xf8f2ee,
          roughness: 0.68,
        }),
      );
      scene.traverse((object) => {
        if (!(object instanceof THREE.Mesh)) return;
        assignComponentGroups(object.geometry, (bounds) => (isDuvetComponent(bounds) ? 0 : 1));
        object.material = [linen, ivory];
      });
    } else if (kind === 'sofa') {
      // The export has the authored diffuse boundary baked into two geometry
      // objects. Keep the source's timber edge and feet together, so the
      // cloth normal map never leaks onto the dark wood trim.
      const linen = this.withEnvironment(
        linenMaterial(this.textures, 0xf0d5dc, { width: 2.18, height: 2.18 }),
      );
      const timber = this.withEnvironment(
        // The split export measures 0.5582 m² of frame over 0.2585 authored
        // UV m² (sqrt(area / uvArea) = 1.4695 m per UV). timberMaterial
        // applies Wood095's calibrated 0.7 m × 0.35 m tile to this density.
        timberMaterial(this.textures, { width: 1.4695, height: 1.4695 }),
      );
      const splitBySourceMaterial = names.some(
        (name) => name === 'Sofa_01_upholstery' || name === 'Sofa_01_frame',
      );
      scene.traverse((object) => {
        if (!(object instanceof THREE.Mesh)) return;
        if (splitBySourceMaterial) {
          object.material = object.name === 'Sofa_01_upholstery' ? linen : timber;
          return;
        }
        // Compatibility path for a pre-split checkout: all broad cushion
        // components use cloth and the small feet use timber.
        assignComponentGroups(object.geometry, (bounds) =>
          isSofaUpholsteryComponent(bounds) ? 0 : 1,
        );
        object.material = [linen, timber];
      });
    } else {
      const linen = this.withEnvironment(
        linenMaterial(this.textures, 0xf1c6d2, { width: 1.2, height: 1.2 }),
      );
      scene.traverse((object) => {
        if (object instanceof THREE.Mesh) object.material = linen;
      });
    }

    for (const material of original) release(material, this.textures);
    return true;
  }

  /** Give a material the borrowed map at the furniture's share of the room's strength. */
  private borrow<T extends THREE.MeshStandardMaterial>(material: T): T {
    material.envMap = this.environment();
    material.envMapIntensity = FURNITURE_REFLECTION * this.roomIntensity;
    this.reflective.add(material);
    return material;
  }

  private withEnvironment<T extends THREE.MeshStandardMaterial>(material: T): T {
    this.borrow(material);
    // These maps are applied to glTF UVs. TextureLoader defaults to a canvas
    // orientation, while glTF's UV origin is already at the lower left.
    for (const texture of [material.map, material.normalMap, material.roughnessMap]) {
      if (texture) {
        texture.flipY = false;
        texture.needsUpdate = true;
      }
    }
    return material;
  }

  /** Lay the contact patch under a loaded piece; without a canvas there is none. */
  private ground(spec: FurnitureSpec, [width, depth]: readonly [number, number]): void {
    this.contact ??= contactShadow(this.textures);
    if (!this.contact) return;
    const patch = new THREE.Mesh(
      new THREE.PlaneGeometry(width, depth).rotateX(-Math.PI / 2),
      new THREE.MeshBasicMaterial({
        map: this.contact,
        color: 0x000000,
        transparent: true,
        opacity: 0.5,
        depthWrite: false,
      }),
    );
    // Above the boards, below the rug's 7 mm.
    patch.position.set(spec.position[0], 0.003, spec.position[2]);
    patch.rotation.y = spec.rotationY;
    this.root.add(patch);
  }

  private load(loader: GLTFLoader, spec: FurnitureSpec): void {
    loader.load(
      spec.url,
      ({ scene }) => {
        if (this.disposed) {
          dispose(scene);
          return;
        }
        scene.position.set(...spec.position);
        scene.rotation.set(0, spec.rotationY, spec.rotationZ ?? 0, 'ZYX');
        scene.scale.setScalar(spec.scale ?? 1);
        const appliedFinish = spec.finishKind
          ? this.applyFurnitureFinish(scene, spec.finishKind)
          : false;
        if (spec.clock) {
          const original = new Set<THREE.Material>();
          const dial = clockDial();
          scene.traverse((object) => {
            if (!(object instanceof THREE.Mesh)) return;
            for (const material of Array.isArray(object.material)
              ? object.material
              : [object.material]) {
              original.add(material);
            }
            const hand = object.name.includes('hand');
            const glass =
              object.name.toLowerCase().includes('glass') ||
              (object.material instanceof THREE.Material && object.material.name.includes('glass'));
            object.material = new THREE.MeshStandardMaterial({
              name: glass ? 'clock-glazing' : hand ? 'clock-hand' : 'clock-case-and-dial',
              map: !(hand || glass) ? dial : null,
              color: hand ? 0x555a54 : 0xffffff,
              roughness: glass ? 0.12 : 0.6,
              metalness: hand ? 0.15 : 0,
              transparent: glass,
              opacity: glass ? 0.05 : 1,
              depthWrite: !glass,
            });
          });
          for (const material of original) release(material, this.textures);
          this.clock = ClockHands.find(scene);
          this.clock?.set(new Date());
        }
        scene.traverse((object) => {
          if (!(object instanceof THREE.Mesh)) return;
          object.castShadow = true;
          object.receiveShadow = true;
          if (spec.url === PLANT_URL && object.name === 'potted_plant_01_pot') {
            const source = object.material;
            if (source instanceof THREE.MeshStandardMaterial) {
              // The source material is also used by stems and stones. Clone the
              // finish only for the vessel, keeping those scans and the foliage.
              const pot = source.clone();
              pot.map = null;
              pot.metalnessMap = null;
              pot.roughnessMap = null;
              pot.color.set(0xcdd5c7);
              pot.roughness = 0.9;
              pot.metalness = 0;
              pot.normalScale.set(0.2, 0.2);
              object.material = pot;
            }
          }
          const materials = (
            Array.isArray(object.material) ? object.material : [object.material]
          ).map((material) => {
            if (!/_glass$/i.test(material.name)) return material;
            // Scanned glass contains dark reflections of the source room. A clear
            // pane lets this room, rather than that photograph, sit over what it covers.
            release(material);
            return new THREE.MeshStandardMaterial({
              name: 'picture-glazing',
              color: 0xffffff,
              metalness: 0,
              roughness: 0.12,
              transparent: true,
              opacity: 0.06,
              depthWrite: false,
            });
          });
          object.material = Array.isArray(object.material) ? materials : materials[0];
          if (appliedFinish) return;
          if (spec.finishKind) {
            // A mocked or malformed asset without the expected node name gets
            // the same safe fallback as a flat finish. This keeps late
            // callbacks renderable while real furniture takes the component
            // path above.
            for (const material of materials) release(material, this.textures);
            const color =
              spec.finishKind === 'bed'
                ? 0xf8f2ee
                : spec.finishKind === 'sofa'
                  ? 0xf0d5dc
                  : 0xf1c6d2;
            object.material = this.borrow(
              new THREE.MeshStandardMaterial({
                color,
                roughness: spec.finishKind === 'pillows' ? 0.88 : 0.72,
              }),
            );
            return;
          }
          if (!spec.finish) {
            for (const material of materials) {
              if (!(material instanceof THREE.MeshStandardMaterial)) continue;
              if (spec.artwork && material.name.endsWith('_artwork')) {
                const original = material.map;
                const replacement = new THREE.TextureLoader().load(spec.artwork);
                replacement.colorSpace = THREE.SRGBColorSpace;
                replacement.flipY = false;
                // The scan's picture sits in a corner of its atlas; stretch the
                // replacement over exactly the UV rectangle the pane uses.
                const uv = object.geometry.getAttribute('uv');
                const box = new THREE.Box2();
                for (let i = 0; i < uv.count; i++) {
                  box.expandByPoint(new THREE.Vector2(uv.getX(i), uv.getY(i)));
                }
                const size = box.getSize(new THREE.Vector2());
                replacement.repeat.set(1 / size.x, 1 / size.y);
                replacement.offset.set(-box.min.x / size.x, -box.min.y / size.y);
                replacement.anisotropy = 8;
                material.map = replacement;
                material.normalMap = null;
                material.color.set(0xffffff);
                material.needsUpdate = true;
                original?.dispose();
              }
              this.borrow(material);
            }
            return;
          }
          for (const material of materials) release(material, this.textures);
          object.material = this.borrow(
            new THREE.MeshStandardMaterial({
              color: spec.finish.color,
              roughness: spec.finish.roughness,
            }),
          );
        });
        this.root.add(scene);
        if (spec.contact) this.ground(spec, spec.contact);
      },
      undefined,
      (error) => console.warn(`Unable to load room furniture: ${spec.url}`, error),
    );
  }
}

interface ComponentBounds {
  min: THREE.Vector3;
  max: THREE.Vector3;
  extent: THREE.Vector3;
}

/** The broad, low component measured on GothicBed_01 is the draped duvet. */
function isDuvetComponent(bounds: ComponentBounds): boolean {
  const { x, y, z } = bounds.extent;
  return x > 0.9 && z > 0.9 && y > 0.2 && y < Math.max(x, z) * 0.55;
}

/** Sofa upholstery includes the low seat/front component; only the six feet are tiny. */
function isSofaUpholsteryComponent(bounds: ComponentBounds): boolean {
  const { x, y, z } = bounds.extent;
  return x > 1.1 && z > 0.35 && y > 0.1;
}

/**
 * Add material groups by welded-position connected component.
 *
 * The source GLBs interleave triangles from several components, so one group
 * per component would require reordering the index buffer. Consecutive runs
 * retain the original index order and still let the renderer choose the right
 * material for every triangle. Vertex positions and UVs remain untouched.
 */
function assignComponentGroups(
  geometry: THREE.BufferGeometry,
  materialFor: (bounds: ComponentBounds) => number,
): void {
  const position = geometry.getAttribute('position');
  if (!position || position.itemSize < 3) return;
  const index = geometry.getIndex();
  const indexCount = index?.count ?? position.count;
  const vertexAt = (offset: number): number => index?.getX(offset) ?? offset;
  const parent = Int32Array.from({ length: position.count }, (_, i) => i);

  const find = (value: number): number => {
    let root = value;
    while (parent[root] !== root) {
      parent[root] = parent[parent[root] ?? root] ?? root;
      root = parent[root] ?? root;
    }
    return root;
  };
  const union = (left: number, right: number): void => {
    const a = find(left);
    const b = find(right);
    if (a !== b) parent[b] = a;
  };

  // Weld only for connectivity. The attributes themselves stay byte-for-byte
  // in place, including separate UV islands at a shared geometric seam.
  const welded = new Map<string, number>();
  for (let i = 0; i < position.count; i++) {
    const key = [position.getX(i), position.getY(i), position.getZ(i)]
      .map((value) => Math.round(value * 100_000))
      .join(',');
    const existing = welded.get(key);
    if (existing === undefined) welded.set(key, i);
    else union(i, existing);
  }
  for (let offset = 0; offset + 2 < indexCount; offset += 3) {
    const a = vertexAt(offset);
    const b = vertexAt(offset + 1);
    const c = vertexAt(offset + 2);
    union(a, b);
    union(a, c);
  }

  const boundsByRoot = new Map<number, ComponentBounds>();
  for (let i = 0; i < position.count; i++) {
    const root = find(i);
    let bounds = boundsByRoot.get(root);
    if (!bounds) {
      const point = new THREE.Vector3(position.getX(i), position.getY(i), position.getZ(i));
      bounds = { min: point.clone(), max: point.clone(), extent: new THREE.Vector3() };
      boundsByRoot.set(root, bounds);
    } else {
      bounds.min.min(new THREE.Vector3(position.getX(i), position.getY(i), position.getZ(i)));
      bounds.max.max(new THREE.Vector3(position.getX(i), position.getY(i), position.getZ(i)));
    }
  }
  for (const bounds of boundsByRoot.values()) bounds.extent.subVectors(bounds.max, bounds.min);

  const triangleRoots: number[] = [];
  for (let offset = 0; offset + 2 < indexCount; offset += 3) {
    triangleRoots.push(find(vertexAt(offset)));
  }
  geometry.clearGroups();
  if (triangleRoots.length === 0) return;

  const materialByRoot = new Map<number, number>();
  const materialAt = (root: number): number => {
    const existing = materialByRoot.get(root);
    if (existing !== undefined) return existing;
    const bounds = boundsByRoot.get(root);
    const material = bounds ? materialFor(bounds) : 0;
    materialByRoot.set(root, material);
    return material;
  };
  let start = 0;
  let material = materialAt(triangleRoots[0] ?? 0);
  for (let triangle = 1; triangle < triangleRoots.length; triangle++) {
    const next = materialAt(triangleRoots[triangle] ?? 0);
    if (next === material) continue;
    geometry.addGroup(start, triangle * 3 - start, material);
    start = triangle * 3;
    material = next;
  }
  geometry.addGroup(start, triangleRoots.length * 3 - start, material);
}

function dispose(root: THREE.Object3D): void {
  const materials = new Set<THREE.Material>();
  root.traverse((object) => {
    if (!(object instanceof THREE.Mesh)) return;
    object.geometry.dispose();
    for (const material of Array.isArray(object.material) ? object.material : [object.material]) {
      materials.add(material);
    }
  });
  for (const material of materials) release(material);
}

/**
 * Dispose a material and the scanned textures it owns.
 *
 * The borrowed environment map is skipped: it belongs to the runtime and is
 * shared with every room.
 */
function release(material: THREE.Material, owned: TextureBin = []): void {
  const envMap = material instanceof THREE.MeshStandardMaterial ? material.envMap : null;
  for (const value of Object.values(material)) {
    if (value instanceof THREE.Texture && value !== envMap && !owned.includes(value))
      value.dispose();
  }
  material.dispose();
}
