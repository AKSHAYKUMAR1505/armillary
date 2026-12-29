import { describe, expect, it, vi } from 'vitest';
import { computeLayout, getPlaqueRect } from '../src/layout';
import { rectsOverlap } from '../src/collision';
import { Orrery } from '../src/orrery';
import { createRecordingCanvas, PROJECT } from './helpers';

const wide = { ...PROJECT, name: '\u65e5'.repeat(20) };
const narrow = { id: 'p2', name: 'i'.repeat(20), root: '/narrow' };
const emoji = { ...wide, name: '\u{1f680}'.repeat(20) };
const viewport = { width: 1200, height: 800, seed: 42 };

describe('project name plaques', () => {
  it('accounts for CJK and emoji once per displayed character without a canvas', () => {
    const { suns } = computeLayout([wide, narrow], [], viewport);
    const [big, small] = suns.map(getPlaqueRect);
    const emojiLayout = computeLayout([emoji], [], viewport);
    expect(big.width).toBeGreaterThan(260);
    expect(getPlaqueRect(emojiLayout.suns[0]).width).toBe(big.width);
    expect(small.width).toBeLessThan(big.width);
    expect(rectsOverlap(big, small)).toBe(false);
  });

  it('reuses measured widths across frames and refreshes them without moving the suns', () => {
    const { canvas } = createRecordingCanvas();
    const ctx = canvas.getContext('2d')!;
    const fonts = new EventTarget();
    Object.defineProperty(canvas, 'ownerDocument', { value: { fonts } });
    let fontLoaded = false;
    const measureText = vi.fn((text: string) => ({
      width: text === wide.name ? (fontLoaded ? 301 : 270) : 78,
    }));
    const measured = new Proxy(ctx, {
      get(target, key) {
        return key === 'measureText' ? measureText : Reflect.get(target, key);
      },
    });
    vi.spyOn(canvas, 'getContext').mockReturnValue(measured);
    const orrery = new Orrery(canvas, { ...viewport, paused: true });
    const positions = () => orrery.getLayout().suns.map(({ x, y }) => [x, y]);
    const widths = () => orrery.getLayout().suns.map((sun) => getPlaqueRect(sun).width);
    try {
      orrery.setData([wide, narrow], []);
      const initial = positions();
      expect(widths()).toEqual([292, 100]);
      orrery.renderAt(10);
      orrery.renderAt(20);
      expect(measureText.mock.calls.filter(([text]) => text === wide.name)).toHaveLength(1);
      fontLoaded = true;
      fonts.dispatchEvent(new Event('loadingdone'));
      orrery.renderAt(30);
      expect(widths()).toEqual([323, 100]);
      expect(positions()).toEqual(initial);
      expect(measureText.mock.calls.filter(([text]) => text === wide.name)).toHaveLength(2);
    } finally {
      orrery.destroy();
    }
  });
});
