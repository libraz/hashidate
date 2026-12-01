/**
 * Joint trails for `tools/capture/motion.ts --trail`: one image per gesture
 * with the path each hand, elbow and the head took, over a speed plot.
 *
 * The page's animation frames are delivered by hand at a fixed 60 Hz step, so
 * the spacing of the dots along a path is speed and nothing else. Between
 * captures the same driver delivers one step per real frame, which keeps the
 * renderer's reports flowing. The runtime is reached through the dev server's
 * own module, so the viewer carries no hook for this.
 */

import type { Browser, Page } from 'playwright';
import { sleep } from '../shared/dev-servers';

const STEP_MS = 1000 / 60;
/** Frames between two dots on a path: 100 ms. */
const DOT_FRAMES = 6;
/** Frames between two drawn frames, one of which the image is laid over: 500 ms. */
const SHOT_FRAMES = 30;
/** Real time for a command to cross the socket while the page's clock is held. */
const COMMAND_DELIVERY_MS = 150;
// At rest: under a centimetre a poll, which idle breathing stays well inside, five polls running.
const SETTLE_POLL_MS = 100;
const SETTLE_METRES = 0.01;
const SETTLE_POLLS = 5;
const SETTLE_LIMIT_POLLS = 150;
const FRAME = { width: 1280, height: 720 };
const PLOT_HEIGHT = 220;

const PLOTTED = ['hand.R', 'hand.L', 'lowerArm.R', 'lowerArm.L', 'head'] as const;
/** The hips are read as the body the other joints ride on, and are not drawn. */
const SLOTS = [...PLOTTED, 'hips'] as const;
type Plotted = (typeof PLOTTED)[number];
type Slot = (typeof SLOTS)[number];
/** A change of speed inside one frame that counts as a step, in metres a second. */
const STEP_SPEED = 0.4;

interface Series {
  slot: Plotted;
  label: string;
  colour: string;
  dashed: boolean;
}

// Hue is the side, dash is the joint; steps validated on the plot's dark surface.
const SERIES: readonly Series[] = [
  { slot: 'hand.R', label: 'hand R', colour: '#338ced', dashed: false },
  { slot: 'hand.L', label: 'hand L', colour: '#e76624', dashed: false },
  { slot: 'lowerArm.R', label: 'elbow R', colour: '#338ced', dashed: true },
  { slot: 'lowerArm.L', label: 'elbow L', colour: '#e76624', dashed: true },
  { slot: 'head', label: 'head', colour: '#00a888', dashed: false },
];
const SURFACE = '#191919';
const TEXT = '#efefef';
const TEXT_SECONDARY = '#9c9c9c';
const GRID = '#383838';

/** One joint in one frame: page pixels and world metres. */
interface Joint {
  x: number;
  y: number;
  world: [number, number, number];
}

type Frame = Record<Slot, Joint>;

interface Driver {
  attach(): Promise<void>;
  attached(): boolean;
  hold(): void;
  release(): void;
  read(): Frame;
  run(frames: number): { frames: Frame[]; image: string };
}

export interface Trail {
  stepMs: number;
  /** Offset of the frame the image is drawn over. */
  baseOffsetMs: number;
  /** Fastest step of each joint, in metres a second. */
  peakSpeed: Record<Plotted, number>;
  /**
   * Frames in which each joint's speed changed by more than `STEP_SPEED`, measured from the
   * hips: a hop carries the arms without counting, an arm that jumps on its own does.
   */
  steps: Record<Plotted, number>;
  frames: Frame[];
}

/** The page's driver. Inlined into each `evaluate`, which ships only its own body. */
type Global = { __trail: Driver };

/** Runs in the page before any of its scripts; self-contained, it is shipped as source. */
function installDriver({ stepMs, slots }: { stepMs: number; slots: readonly string[] }): void {
  interface Matrix {
    elements: number[];
  }
  interface RuntimeLike {
    camera: { matrixWorldInverse: Matrix; projectionMatrix: Matrix };
    renderer: { domElement: HTMLCanvasElement };
    postStage: { render?: () => void };
    current: { profile: { bones: Record<string, { matrixWorld: Matrix } | undefined> } } | null;
  }
  type Tick = (this: RuntimeLike, ...args: unknown[]) => void;
  /** Steps one real frame may deliver; past it the page was stalled, not slow. */
  const MAX_CATCH_UP = 30;

  const realNow = performance.now.bind(performance);
  let clock = 0;
  const dateOrigin = Date.now();
  performance.now = () => clock;
  Date.now = () => dateOrigin + Math.floor(clock);
  const realFrame = window.requestAnimationFrame.bind(window);
  let queue: Array<{ id: number; cb: FrameRequestCallback }> = [];
  let nextId = 1;
  window.requestAnimationFrame = (cb) => {
    const id = nextId++;
    queue.push({ id, cb });
    return id;
  };
  window.cancelAnimationFrame = (id) => {
    queue = queue.filter((q) => q.id !== id);
  };
  const step = (): void => {
    clock += stepMs;
    const due = queue;
    queue = [];
    for (const { cb } of due) cb(clock);
  };
  let runtime: RuntimeLike | null = null;
  /**
   * Deliver `frames` steps, drawing the last one only when `draw` asks. `drawFrame` has the
   * matrices current before the draw, and a headless draw is software-rendered across every
   * core, so nothing is drawn that no image is taken from.
   */
  const advance = (frames: number, draw: boolean, each?: () => void): void => {
    const stage = runtime?.postStage;
    for (let i = 1; i <= frames; i++) {
      if (stage && !(draw && i === frames)) stage.render = () => {};
      try {
        step();
      } finally {
        if (stage) delete stage.render;
      }
      each?.();
    }
  };
  // Unheld, the page keeps pace with the wall clock, so what the renderer reports arrives
  // when a reader of the control API expects it.
  let held = false;
  let behind = realNow();
  const pump = (): void => {
    realFrame(pump);
    const now = realNow();
    const due = Math.min(MAX_CATCH_UP, Math.floor((now - behind) / stepMs));
    if (held || due < 1) {
      if (held) behind = now;
      return;
    }
    behind = due === MAX_CATCH_UP ? now : behind + due * stepMs;
    // Until the runtime is attached every step draws, so there is nothing to catch up with.
    advance(runtime ? due : 1, false);
  };
  realFrame(pump);
  const apply = (m: Matrix, [x, y, z, w]: number[]): number[] => {
    const e = m.elements;
    return [
      e[0] * x + e[4] * y + e[8] * z + e[12] * w,
      e[1] * x + e[5] * y + e[9] * z + e[13] * w,
      e[2] * x + e[6] * y + e[10] * z + e[14] * w,
      e[3] * x + e[7] * y + e[11] * z + e[15] * w,
    ];
  };
  const read = (): Record<string, unknown> => {
    const cur = runtime?.current;
    if (!(runtime && cur)) throw new Error('no avatar is standing');
    const rect = runtime.renderer.domElement.getBoundingClientRect();
    const frame: Record<string, unknown> = {};
    for (const slot of slots) {
      const bone = cur.profile.bones[slot];
      if (!bone) throw new Error(`the profile resolved no ${slot} bone`);
      const e = bone.matrixWorld.elements;
      const world = [e[12], e[13], e[14]];
      const clip = apply(
        runtime.camera.projectionMatrix,
        apply(runtime.camera.matrixWorldInverse, [...world, 1]),
      );
      frame[slot] = {
        x: rect.left + (clip[0] / clip[3] / 2 + 0.5) * rect.width,
        y: rect.top + (0.5 - clip[1] / clip[3] / 2) * rect.height,
        world,
      };
    }
    return frame;
  };

  (globalThis as unknown as { __trail: unknown }).__trail = {
    async attach(): Promise<void> {
      // Through a variable, so neither the type checker nor the bundler resolves it here.
      const path = '/src/viewer/scene/runtime/index.ts';
      const module = (await import(/* @vite-ignore */ path)) as Record<
        string,
        { prototype: { tick: Tick } }
      >;
      const proto = module.AvatarRuntime.prototype;
      const tick = proto.tick;
      if (typeof tick !== 'function') throw new Error('AvatarRuntime has no tick method');
      proto.tick = function (...args) {
        runtime = this;
        return tick.apply(this, args);
      };
    },
    attached: () => runtime !== null,
    hold(): void {
      held = true;
    },
    release(): void {
      held = false;
    },
    read,
    run(frames: number): { frames: unknown[]; image: string } {
      if (!runtime) throw new Error('no runtime is attached');
      const out: unknown[] = [];
      advance(frames, true, () => out.push(read()));
      // In the task that drew it, while the drawing buffer is still readable.
      return { frames: out, image: runtime.renderer.domElement.toDataURL('image/png') };
    },
  };
}

/** Take over the page's frames. Call before the page navigates. */
export async function installTrail(page: Page): Promise<void> {
  // tsx wraps named functions in a helper the page does not have.
  await page.addInitScript('globalThis.__name = (f) => f;');
  await page.addInitScript(installDriver, { stepMs: STEP_MS, slots: SLOTS });
}

/** Find the page's runtime. Call once its avatar is up. */
export async function attachTrail(page: Page): Promise<void> {
  await page.evaluate(() => (globalThis as unknown as Global).__trail.attach());
  await page.waitForFunction(() => (globalThis as unknown as Global).__trail.attached());
}

const distance = (a: readonly number[], b: readonly number[]): number =>
  Math.hypot(...a.map((v, i) => v - b[i]));

/**
 * Wait until the arms have stopped. A gesture reports released the moment it
 * lets go, which is before the arms are back at rest.
 */
export async function settleTrail(page: Page): Promise<void> {
  const read = () => page.evaluate(() => (globalThis as unknown as Global).__trail.read());
  let last = await read();
  for (let still = 0, polls = 0; still < SETTLE_POLLS; polls++) {
    if (polls > SETTLE_LIMIT_POLLS) throw new Error('the arms never came to rest');
    await sleep(SETTLE_POLL_MS);
    const now = await read();
    const moved = Math.max(...SLOTS.map((slot) => distance(now[slot].world, last[slot].world)));
    still = moved < SETTLE_METRES ? still + 1 : 0;
    last = now;
  }
}

/** Metres a second over the step that ended on each point; the first has none. */
function speedsAlong(points: readonly (readonly number[])[]): number[] {
  return points.map((point, i) =>
    i === 0 ? 0 : distance(point, points[i - 1]) / (STEP_MS / 1000),
  );
}

function speeds(frames: readonly Frame[], slot: Slot): number[] {
  return speedsAlong(frames.map((frame) => frame[slot].world));
}

/** Frames in which `slot`'s speed, measured from the hips, changed by more than `STEP_SPEED`. */
function steps(frames: readonly Frame[], slot: Plotted): number {
  const speed = speedsAlong(
    frames.map((frame) => frame[slot].world.map((v, k) => v - frame.hips.world[k])),
  );
  let count = 0;
  for (let i = 2; i < speed.length; i++) {
    if (Math.abs(speed[i] - speed[i - 1]) > STEP_SPEED) count++;
  }
  return count;
}

/**
 * Hold the page, let `send` deliver a command, then step through `windowMs` and
 * write the trail image to `file`.
 *
 * The image is drawn over the sampled frame in which a hand is furthest from
 * where it began, so a gesture that returns to rest still shows its arm.
 */
export async function captureTrail(
  page: Page,
  browser: Browser,
  send: () => Promise<unknown>,
  windowMs: number,
  title: string,
  file: string,
): Promise<Trail> {
  await page.evaluate(() => (globalThis as unknown as Global).__trail.hold());
  const frames: Frame[] = [];
  /** One per drawn frame; `shots[k]` is frame `(k + 1) * SHOT_FRAMES`. */
  const shots: string[] = [];
  try {
    await send();
    await sleep(COMMAND_DELIVERY_MS);
    frames.push(await page.evaluate(() => (globalThis as unknown as Global).__trail.read()));
    while ((frames.length - 1) * STEP_MS < windowMs) {
      const ran = await page.evaluate(
        (n) => (globalThis as unknown as Global).__trail.run(n),
        SHOT_FRAMES,
      );
      frames.push(...ran.frames);
      shots.push(ran.image);
    }
  } finally {
    await page.evaluate(() => (globalThis as unknown as Global).__trail.release());
  }

  const reach = (shot: number): number => {
    const frame = frames[(shot + 1) * SHOT_FRAMES];
    return Math.max(
      distance(frame['hand.R'].world, frames[0]['hand.R'].world),
      distance(frame['hand.L'].world, frames[0]['hand.L'].world),
    );
  };
  let base = shots.length - 1;
  for (let shot = 0; shot < shots.length; shot++) {
    if (reach(shot) > reach(base) + 1e-3) base = shot;
  }
  const baseOffsetMs = Math.round((base + 1) * SHOT_FRAMES * STEP_MS);

  const sheet = await browser.newPage({
    viewport: { width: FRAME.width, height: FRAME.height + PLOT_HEIGHT },
    deviceScaleFactor: 1,
  });
  try {
    await sheet.setContent(
      `<body style="margin:0;background:${SURFACE}">${drawing(frames, shots[base], baseOffsetMs, title)}</body>`,
    );
    await sheet.screenshot({ path: file });
  } finally {
    await sheet.close();
  }
  return {
    stepMs: STEP_MS,
    baseOffsetMs,
    peakSpeed: Object.fromEntries(
      PLOTTED.map((slot) => [slot, Number(Math.max(...speeds(frames, slot)).toFixed(3))]),
    ) as Record<Plotted, number>,
    steps: Object.fromEntries(PLOTTED.map((slot) => [slot, steps(frames, slot)])) as Record<
      Plotted,
      number
    >,
    frames,
  };
}

const n = (value: number): string => value.toFixed(1);
const seconds = (frame: number): number => (frame * STEP_MS) / 1000;

function drawing(frames: readonly Frame[], shot: string, baseOffsetMs: number, title: string) {
  const { width, height } = FRAME;
  const parts: string[] = [`<image href="${shot}" width="${width}" height="${height}"/>`];

  // Paths over the frame: a dark halo under each so they read on any backdrop.
  // Clipped to it, because a hand at rest can sit below the shot.
  parts.push(
    `<clipPath id="frame"><rect width="${width}" height="${height}"/></clipPath><g clip-path="url(#frame)">`,
  );
  for (const series of [...SERIES].reverse()) {
    const points = frames.map((f) => `${n(f[series.slot].x)},${n(f[series.slot].y)}`).join(' ');
    const dash = series.dashed ? ' stroke-dasharray="5 4"' : '';
    const weight = series.dashed ? 1.5 : 2.5;
    parts.push(
      `<polyline points="${points}" fill="none" stroke="#000" stroke-opacity="0.55" stroke-width="${weight + 3}" stroke-linecap="round" stroke-linejoin="round"/>`,
      `<polyline points="${points}" fill="none" stroke="${series.colour}" stroke-width="${weight}" stroke-linejoin="round"${dash}/>`,
    );
    if (series.dashed) continue;
    for (let i = 0; i < frames.length; i += DOT_FRAMES) {
      const { x, y } = frames[i][series.slot];
      // Hollow where the path begins, so its direction is readable.
      const fill = i === 0 ? SURFACE : series.colour;
      const stroke = i === 0 ? series.colour : SURFACE;
      parts.push(
        `<circle cx="${n(x)}" cy="${n(y)}" r="4" fill="${fill}" stroke="${stroke}" stroke-width="2"/>`,
      );
    }
  }

  parts.push('</g>');

  // Speed plot.
  const plot = { left: 56, right: width - 24, top: height + 52, bottom: height + PLOT_HEIGHT - 30 };
  const lines = SERIES.map((series) => ({ series, values: speeds(frames, series.slot) }));
  const peak = Math.max(...lines.flatMap((line) => line.values));
  const tick = [0.1, 0.25, 0.5, 1, 2, 5, 10].find((t) => peak <= t * 3) ?? 20;
  const top = Math.max(1, Math.ceil(peak / tick)) * tick;
  const duration = seconds(frames.length - 1);
  const px = (t: number): number => plot.left + (t / duration) * (plot.right - plot.left);
  const py = (v: number): number => plot.bottom - (v / top) * (plot.bottom - plot.top);
  const font = 'font-family="system-ui, sans-serif"';
  const label = `${font} font-size="12"`;

  parts.push(
    `<text x="24" y="${height + 24}" ${font} font-size="14" fill="${TEXT}">${title}</text>`,
    `<text x="24" y="${height + 42}" ${label} fill="${TEXT_SECONDARY}">speed, m/s · dots every ${Math.round(DOT_FRAMES * STEP_MS)} ms · frame at ${(baseOffsetMs / 1000).toFixed(1)} s</text>`,
  );
  for (let v = 0; v <= top + tick / 2; v += tick) {
    parts.push(
      `<line x1="${plot.left}" x2="${plot.right}" y1="${n(py(v))}" y2="${n(py(v))}" stroke="${GRID}"/>`,
      `<text x="${plot.left - 8}" y="${n(py(v) + 4)}" ${label} fill="${TEXT_SECONDARY}" text-anchor="end">${Number(v.toFixed(2))}</text>`,
    );
  }
  for (let t = 0; t <= duration + 1e-6; t += 0.5) {
    parts.push(
      `<text x="${n(px(t))}" y="${plot.bottom + 18}" ${label} fill="${TEXT_SECONDARY}" text-anchor="middle">${t.toFixed(1)} s</text>`,
    );
  }
  const baseX = n(px(baseOffsetMs / 1000));
  parts.push(
    `<line x1="${baseX}" x2="${baseX}" y1="${plot.top}" y2="${plot.bottom}" stroke="${TEXT_SECONDARY}" stroke-dasharray="2 3"/>`,
  );
  for (const { series, values } of [...lines].reverse()) {
    const points = values.map((v, i) => `${n(px(seconds(i)))},${n(py(v))}`).join(' ');
    const dash = series.dashed ? ' stroke-dasharray="5 4"' : '';
    parts.push(
      `<polyline points="${points}" fill="none" stroke="${series.colour}" stroke-width="${series.dashed ? 1.5 : 2}" stroke-linejoin="round"${dash}/>`,
    );
  }
  SERIES.forEach((series, i) => {
    const x = width - 24 - (SERIES.length - i) * 96;
    const y = height + 20;
    const dash = series.dashed ? ' stroke-dasharray="5 4"' : '';
    parts.push(
      `<line x1="${x}" x2="${x + 22}" y1="${y}" y2="${y}" stroke="${series.colour}" stroke-width="2"${dash}/>`,
      `<text x="${x + 28}" y="${y + 4}" ${label} fill="${TEXT}">${series.label}</text>`,
    );
  });

  return `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height + PLOT_HEIGHT}" style="display:block">${parts.join('')}</svg>`;
}
