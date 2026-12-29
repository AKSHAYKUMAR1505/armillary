import type { OrrerySun } from './types';

export const PROJECT_NAME_FONT = '600 13px "Cormorant Garamond", Cormorant, Georgia, serif';
export const PROJECT_NAME_SPACING = 1.6;

const wideGlyph = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}\p{Extended_Pictographic}\p{Regional_Indicator}\u3000-\u303f\uff01-\uff60\uffe0-\uffe6]/u;
const graphemes = typeof Intl.Segmenter === 'function' ? new Intl.Segmenter() : undefined;

export function estimateProjectNameWidth(text: string): number {
  const glyphs = graphemes
    ? Array.from(graphemes.segment(text), ({ segment }) => segment)
    : Array.from(text);
  return glyphs.reduce((width, glyph) => width + (wideGlyph.test(glyph) ? 13 + PROJECT_NAME_SPACING : 8.2), 0);
}

export function getProjectNameWidth(sun: OrrerySun): number {
  return sun.projectNameWidth ?? estimateProjectNameWidth(sun.project.name.toUpperCase());
}

/** One canvas measurement for each displayed name until the font set changes. */
export function projectNameMeasurements(ctx: CanvasRenderingContext2D) {
  const widths = new Map<string, number>();
  return {
    measure(text: string): number {
      const cached = widths.get(text);
      if (cached !== undefined) return cached;
      ctx.save();
      ctx.font = PROJECT_NAME_FONT;
      if ('letterSpacing' in ctx) ctx.letterSpacing = `${PROJECT_NAME_SPACING}px`;
      const measured = ctx.measureText?.(text)?.width;
      ctx.restore();
      const width = Number.isFinite(measured) && measured >= 0 ? measured : estimateProjectNameWidth(text);
      widths.set(text, width);
      return width;
    },
    clear: () => widths.clear(),
  };
}
