import type { WheelItem } from '../lib/ipc';

export interface WheelMetrics {
  size: number;
  cx: number;
  cy: number;
  hubRadius: number;
  innerMinR: number;
  innerMaxR: number;
  outerMinR: number;
  outerMaxR: number;
}

export const WHEEL_METRICS: WheelMetrics = {
  size: 588,
  cx: 294,
  cy: 294,
  hubRadius: 74,
  innerMinR: 82,
  innerMaxR: 176,
  outerMinR: 184,
  outerMaxR: 282,
};

export interface WheelSlot {
  item: WheelItem;
  path: string;
  accentArc: string;
  cx: number;
  cy: number;
  badgeX: number;
  badgeY: number;
  midAngleDeg: number;
  hotkey: number | null;
}

const DEG_TO_RAD = Math.PI / 180;

export function polarPoint(cx: number, cy: number, radius: number, angleDeg: number): { x: number; y: number } {
  const rad = angleDeg * DEG_TO_RAD;
  return {
    x: cx + radius * Math.cos(rad),
    y: cy + radius * Math.sin(rad),
  };
}

/** Builds an SVG path for an annular sector (donut wedge) between `innerR` and `outerR`. */
export function sectorPath(
  cx: number,
  cy: number,
  innerR: number,
  outerR: number,
  startDeg: number,
  endDeg: number,
): string {
  const largeArc = endDeg - startDeg > 180 ? 1 : 0;
  const p1 = polarPoint(cx, cy, outerR, startDeg);
  const p2 = polarPoint(cx, cy, outerR, endDeg);
  const p3 = polarPoint(cx, cy, innerR, endDeg);
  const p4 = polarPoint(cx, cy, innerR, startDeg);
  const f = (n: number) => n.toFixed(2);
  return [
    `M ${f(p1.x)} ${f(p1.y)}`,
    `A ${f(outerR)} ${f(outerR)} 0 ${largeArc} 1 ${f(p2.x)} ${f(p2.y)}`,
    `L ${f(p3.x)} ${f(p3.y)}`,
    `A ${f(innerR)} ${f(innerR)} 0 ${largeArc} 0 ${f(p4.x)} ${f(p4.y)}`,
    'Z',
  ].join(' ');
}

/** Builds a thin arc along the outer rim of a slice to emphasize context-matched suggestions. */
export function arcPath(cx: number, cy: number, radius: number, startDeg: number, endDeg: number): string {
  const largeArc = endDeg - startDeg > 180 ? 1 : 0;
  const p1 = polarPoint(cx, cy, radius, startDeg);
  const p2 = polarPoint(cx, cy, radius, endDeg);
  const f = (n: number) => n.toFixed(2);
  return `M ${f(p1.x)} ${f(p1.y)} A ${f(radius)} ${f(radius)} 0 ${largeArc} 1 ${f(p2.x)} ${f(p2.y)}`;
}

/** Assigns keyboard quick numbers 1..9 to highlighted tools (highest priority first, inner before outer). */
export function assignHotkeys(items: WheelItem[]): Map<string, number> {
  const ranked = items
    .filter((i) => i.highlighted)
    .sort((a, b) => {
      if (b.priority !== a.priority) return b.priority - a.priority;
      if (a.urgent !== b.urgent) return a.urgent ? -1 : 1;
      if (a.ring !== b.ring) return a.ring === 'inner' ? -1 : 1;
      return 0;
    });
  const map = new Map<string, number>();
  ranked.slice(0, 9).forEach((item, idx) => map.set(item.id, idx + 1));
  return map;
}

/** Computes SVG geometry, label centroids, and hotkey badges for both rings. */
export function layoutWheelSlots(items: WheelItem[], metrics: WheelMetrics = WHEEL_METRICS): WheelSlot[] {
  const inner = items.filter((i) => i.ring === 'inner');
  const outer = items.filter((i) => i.ring === 'outer');
  const hotkeys = assignHotkeys(items);
  const slots: WheelSlot[] = [];

  const placeRing = (
    ringItems: WheelItem[],
    innerR: number,
    outerR: number,
    gapDeg: number,
    labelBias: number,
  ) => {
    const count = ringItems.length;
    if (count === 0) return;
    const step = 360 / count;
    // Center slice 0 directly at 12 o'clock (-90 deg).
    const base = -90 - step / 2;
    const labelR = innerR + (outerR - innerR) * labelBias;
    const badgeR = outerR - 14;
    for (let i = 0; i < count; i++) {
      const item = ringItems[i];
      const startDeg = base + i * step + gapDeg / 2;
      const endDeg = base + (i + 1) * step - gapDeg / 2;
      const midAngleDeg = (startDeg + endDeg) / 2;
      const center = polarPoint(metrics.cx, metrics.cy, labelR, midAngleDeg);
      const badge = polarPoint(metrics.cx, metrics.cy, badgeR, endDeg - Math.min(8, step * 0.22));
      slots.push({
        item,
        path: sectorPath(metrics.cx, metrics.cy, innerR, outerR, startDeg, endDeg),
        accentArc: arcPath(metrics.cx, metrics.cy, outerR - 1.6, startDeg + 1.4, endDeg - 1.4),
        cx: center.x,
        cy: center.y,
        badgeX: badge.x,
        badgeY: badge.y,
        midAngleDeg,
        hotkey: hotkeys.get(item.id) ?? null,
      });
    }
  };

  placeRing(inner, metrics.innerMinR, metrics.innerMaxR, 2.8, 0.52);
  placeRing(outer, metrics.outerMinR, metrics.outerMaxR, 2.0, 0.51);
  return slots;
}
