import { describe, expect, it } from 'vitest';
import type { WheelItem } from '../lib/ipc';
import { assignHotkeys, layoutWheelSlots, polarPoint, sectorPath, WHEEL_METRICS } from './wheelGeometry';

function makeItem(overrides: Partial<WheelItem> & { id: string; ring: 'inner' | 'outer' }): WheelItem {
  return {
    label: overrides.id,
    description: '',
    icon: 'home',
    shortcut: '',
    highlighted: false,
    priority: 0,
    reason: null,
    urgent: false,
    ...overrides,
  };
}

describe('wheelGeometry', () => {
  it('places polar points cleanly at cardinal angles', () => {
    const top = polarPoint(100, 100, 50, -90);
    expect(top.x).toBeCloseTo(100, 5);
    expect(top.y).toBeCloseTo(50, 5);

    const right = polarPoint(100, 100, 50, 0);
    expect(right.x).toBeCloseTo(150, 5);
    expect(right.y).toBeCloseTo(100, 5);
  });

  it('builds a closed SVG annular sector path', () => {
    const d = sectorPath(294, 294, 82, 176, -118, -62);
    expect(d.startsWith('M ')).toBe(true);
    expect(d.endsWith('Z')).toBe(true);
    expect(d).toContain('A 176.00 176.00');
    expect(d).toContain('A 82.00 82.00');
  });

  it('lays out 6 inner and 10 outer slots inside the wheel bounds', () => {
    const items: WheelItem[] = [
      ...Array.from({ length: 6 }, (_, i) => makeItem({ id: `in-${i}`, ring: 'inner' })),
      ...Array.from({ length: 10 }, (_, i) => makeItem({ id: `out-${i}`, ring: 'outer' })),
    ];
    const slots = layoutWheelSlots(items, WHEEL_METRICS);
    expect(slots).toHaveLength(16);
    // First inner slot sits directly at 12 o'clock (cx == center, cy < center).
    expect(slots[0].cx).toBeCloseTo(WHEEL_METRICS.cx, 2);
    expect(slots[0].cy).toBeLessThan(WHEEL_METRICS.cy);
    // First outer slot also sits directly at 12 o'clock.
    expect(slots[6].cx).toBeCloseTo(WHEEL_METRICS.cx, 2);
    expect(slots[6].cy).toBeLessThan(slots[0].cy);
    // All labels stay comfortably inside the canvas.
    for (const s of slots) {
      expect(s.cx).toBeGreaterThan(20);
      expect(s.cx).toBeLessThan(WHEEL_METRICS.size - 20);
      expect(s.cy).toBeGreaterThan(20);
      expect(s.cy).toBeLessThan(WHEEL_METRICS.size - 20);
    }
  });

  it('assigns hotkeys 1..9 to highlighted items by priority then ring', () => {
    const items: WheelItem[] = [
      makeItem({ id: 'low-outer', ring: 'outer', highlighted: true, priority: 1 }),
      makeItem({ id: 'high-outer', ring: 'outer', highlighted: true, priority: 3 }),
      makeItem({ id: 'high-inner', ring: 'inner', highlighted: true, priority: 3 }),
      makeItem({ id: 'idle', ring: 'inner', highlighted: false, priority: 0 }),
    ];
    const keys = assignHotkeys(items);
    expect(keys.get('high-inner')).toBe(1);
    expect(keys.get('high-outer')).toBe(2);
    expect(keys.get('low-outer')).toBe(3);
    expect(keys.has('idle')).toBe(false);
  });
});
