import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useWindowedList } from './useWindowedList';

const ROW_HEIGHT = 100; // 92px tall + 8px margin — the margin is the point.
const VIEWPORT = 800;

/**
 * A scroll container whose rows are laid out on a fixed pitch. `offsetHeight`
 * deliberately excludes the margin, exactly as the browser reports it, so a
 * hook that measures height instead of pitch will under-count and be caught.
 */
function makeContainer(renderedCount: () => number) {
  const listeners = new Map<string, () => void>();
  const el = {
    scrollTop: 0,
    clientHeight: VIEWPORT,
    clientWidth: 390,
    addEventListener: (t: string, fn: () => void) => listeners.set(t, fn),
    removeEventListener: (t: string) => listeners.delete(t),
    querySelectorAll: () => {
      const rows = [];
      for (let i = 0; i < renderedCount(); i++) {
        rows.push({
          offsetHeight: ROW_HEIGHT - 8,
          getBoundingClientRect: () => ({ top: i * ROW_HEIGHT }),
        });
      }
      return rows as unknown as NodeListOf<HTMLElement>;
    },
  };
  // Stable ref identity, matching the real component's useRef.
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const ref = { current: el as any };
  return { el, ref, scroll: (to: number) => { el.scrollTop = to; listeners.get('scroll')?.(); } };
}

/** The last ResizeObserver's callback, to stand for a layout change. */
let resized: () => void = () => {};

beforeEach(() => {
  // jsdom has no ResizeObserver. Leave requestAnimationFrame alone — React
  // schedules through it, and replacing it with a synchronous stub sends the
  // renderer into unbounded recursion.
  vi.stubGlobal('ResizeObserver', class {
    constructor(callback: () => void) { resized = callback; }
    observe() {}
    disconnect() {}
  });
});

/** Let the hook's rAF-coalesced scroll handler run. */
async function settle() {
  await act(async () => { await new Promise(r => setTimeout(r, 32)); });
}

afterEach(() => vi.unstubAllGlobals());

describe('useWindowedList', () => {
  it('renders everything and adds no padding when disabled', () => {
    const { ref } = makeContainer(() => 0);
    const { result } = renderHook(() => useWindowedList({
      containerRef: ref,
      itemCount: 500,
      enabled: false,
    }));
    expect(result.current).toEqual({
      startIndex: 0, endIndex: 500, topPadding: 0, bottomPadding: 0,
    });
  });

  it('renders a small window of a long list and pads the rest', () => {
    let rendered = 0;
    const { ref } = makeContainer(() => rendered);
    const { result, rerender } = renderHook(() => useWindowedList({
      containerRef: ref,
      itemCount: 1300,
      enabled: true,
    }));
    rendered = result.current.endIndex - result.current.startIndex;
    rerender();

    const { startIndex, endIndex, topPadding, bottomPadding } = result.current;
    expect(startIndex).toBe(0);
    // One viewport of rows plus overscan — a tiny fraction of 1300.
    expect(endIndex).toBeGreaterThan(0);
    expect(endIndex).toBeLessThan(50);
    expect(topPadding).toBe(0);
    expect(bottomPadding).toBeGreaterThan(0);
  });

  // Regression: rows carry a bottom margin that offsetHeight omits. Measuring
  // height instead of row-to-row pitch under-counts ~8px per row, which over a
  // long list makes the end of the list unreachable.
  it('derives row pitch including margins, so total height matches the list', () => {
    let rendered = 0;
    const { ref } = makeContainer(() => rendered);
    const { result, rerender } = renderHook(() => useWindowedList({
      containerRef: ref,
      itemCount: 1000,
      enabled: true,
    }));
    rendered = result.current.endIndex - result.current.startIndex;
    rerender();

    const { startIndex, endIndex, topPadding, bottomPadding } = result.current;
    const renderedHeight = (endIndex - startIndex) * ROW_HEIGHT;
    expect(topPadding + renderedHeight + bottomPadding).toBe(1000 * ROW_HEIGHT);
  });

  it('moves the window as the container scrolls', async () => {
    let rendered = 0;
    const { ref, scroll } = makeContainer(() => rendered);
    const { result, rerender } = renderHook(() => useWindowedList({
      containerRef: ref,
      itemCount: 1000,
      enabled: true,
    }));
    rendered = result.current.endIndex - result.current.startIndex;
    rerender();
    expect(result.current.startIndex).toBe(0);

    await settle();
    scroll(500 * ROW_HEIGHT);
    await settle();
    rerender();
    // Around row 500, not anchored back at the top.
    expect(result.current.startIndex).toBeGreaterThan(480);
    expect(result.current.endIndex).toBeLessThan(540);
    expect(result.current.topPadding).toBeGreaterThan(0);

    // Scrolling to the end must reach the final row, not stop short.
    scroll(1000 * ROW_HEIGHT - VIEWPORT);
    await settle();
    rerender();
    expect(result.current.endIndex).toBe(1000);
    expect(result.current.bottomPadding).toBe(0);
  });

  // Regression: rows are not uniform — a title may wrap to one line or two — so
  // each window measures a different average pitch. When measurement fed
  // straight back into the range, recomputing swapped in rows of a different
  // average and recomputed again, which React reports as "Maximum update depth
  // exceeded" on a fast scroll. Model that by giving each distinct window its
  // own pitch, so the estimate has no fixed point.
  it('settles when every window measures a different row pitch', async () => {
    const pitchByWindow = new Map<number, number>();
    let renderedStart = 0;
    const listeners = new Map<string, () => void>();
    const el = {
      scrollTop: 5000,
      clientHeight: VIEWPORT,
      addEventListener: (t: string, fn: () => void) => listeners.set(t, fn),
      removeEventListener: (t: string) => listeners.delete(t),
      querySelectorAll: () => {
        if (!pitchByWindow.has(renderedStart)) {
          pitchByWindow.set(renderedStart, pitchByWindow.size % 2 === 0 ? 92 : 112);
        }
        const pitch = pitchByWindow.get(renderedStart)!;
        return Array.from({ length: 20 }, (_, i) => ({
          offsetHeight: pitch - 8,
          getBoundingClientRect: () => ({ top: i * pitch }),
        })) as unknown as NodeListOf<HTMLElement>;
      },
    };
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const ref = { current: el as any };

    const { result } = renderHook(() => {
      const r = useWindowedList({ containerRef: ref, itemCount: 2000, enabled: true });
      renderedStart = r.startIndex; // what the DOM would be showing
      return r;
    });
    await settle();

    for (const top of [5200, 5400, 5600]) {
      el.scrollTop = top;
      listeners.get('scroll')?.();
      await settle();
    }

    const { startIndex, endIndex } = result.current;
    expect(endIndex - startIndex).toBeLessThan(60);
    expect(startIndex).toBeGreaterThan(0);
  });

  // Regression: on iOS a fling through a long list sped up and then stopped on
  // a blank screen. Each window nudged the row-height estimate, and the top
  // spacer (startIndex × estimate) was then sized with a different estimate
  // than the one that chose startIndex. Deep in the list a 1px change moves
  // the rows by hundreds of pixels, so they slid out from under the viewport
  // and nothing re-rendered once the scroll stopped.
  it('keeps the rendered rows under the viewport when row pitch varies', async () => {
    let renderedStart = 0;
    const pitchAt = (start: number) => (Math.floor(start / 10) % 2 === 0 ? 92 : 112);
    const listeners = new Map<string, () => void>();
    const el = {
      scrollTop: 0,
      clientHeight: VIEWPORT,
      addEventListener: (t: string, fn: () => void) => listeners.set(t, fn),
      removeEventListener: (t: string) => listeners.delete(t),
      querySelectorAll: () => {
        const pitch = pitchAt(renderedStart);
        return Array.from({ length: 20 }, (_, i) => ({
          offsetHeight: pitch - 8,
          getBoundingClientRect: () => ({ top: i * pitch }),
        })) as unknown as NodeListOf<HTMLElement>;
      },
    };
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const ref = { current: el as any };

    const { result, rerender } = renderHook(() => {
      const r = useWindowedList({ containerRef: ref, itemCount: 2000, enabled: true });
      renderedStart = r.startIndex;
      return r;
    });
    await settle();

    // A fling: many scroll events, each landing on a new window of rows. The
    // sidebar also re-renders for its own reasons (streaming state, list
    // updates) without the window moving, which is when a refined estimate
    // reaches the spacer.
    for (let top = 2000; top <= 60000; top += 2000) {
      el.scrollTop = top;
      listeners.get('scroll')?.();
      await settle();
      rerender();
    }

    const { startIndex, endIndex, topPadding } = result.current;
    const renderedBottom = topPadding + (endIndex - startIndex) * pitchAt(startIndex);
    expect(topPadding).toBeLessThanOrEqual(el.scrollTop);
    expect(renderedBottom).toBeGreaterThanOrEqual(el.scrollTop + VIEWPORT);
  });

  // Regression: on mobile Safari, scrolling search results (where only some
  // rows carry a snippet) raced ahead of the finger. The top spacer was
  // rows × one estimated height, so each row leaving the window was replaced
  // by a different height than its own, and the content jumped by the
  // difference. Chromium's scroll anchoring hides that; Safari does not.
  it('keeps a row in place while the window moves past rows of other heights', async () => {
    const pitchOf = (i: number) => (i % 3 === 0 ? 140 : 80);
    let renderedStart = 0;
    let renderedEnd = 0;
    const listeners = new Map<string, () => void>();
    const el = {
      scrollTop: 0,
      clientHeight: VIEWPORT,
      addEventListener: (t: string, fn: () => void) => listeners.set(t, fn),
      removeEventListener: (t: string) => listeners.delete(t),
      querySelectorAll: () => {
        const rows = [];
        let top = 0;
        for (let i = renderedStart; i < renderedEnd; i++) {
          const rowTop = top;
          rows.push({ offsetHeight: pitchOf(i) - 8, style: {}, getBoundingClientRect: () => ({ top: rowTop }) });
          top += pitchOf(i);
        }
        return rows as unknown as NodeListOf<HTMLElement>;
      },
    };
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const ref = { current: el as any };
    const { result, rerender } = renderHook(() => {
      const r = useWindowedList({ containerRef: ref, itemCount: 1000, enabled: true });
      renderedStart = r.startIndex;
      renderedEnd = r.endIndex;
      return r;
    });
    await settle();
    rerender();

    // Where row j sits in the scrolled content: the spacer plus the real
    // heights of the rendered rows above it.
    const contentTop = (j: number) => {
      const { startIndex, topPadding } = result.current;
      let y = topPadding;
      for (let i = startIndex; i < j; i++) y += pitchOf(i);
      return y;
    };

    let moved = 0;
    for (let top = 200; top <= 8000; top += 200) {
      const tracked = result.current.startIndex + 10;
      const before = contentTop(tracked);
      el.scrollTop = top;
      listeners.get('scroll')?.();
      await settle();
      rerender();
      expect(result.current.startIndex).toBeLessThanOrEqual(tracked);
      if (Math.abs(contentTop(tracked) - before) > 1) moved++;
    }
    expect(result.current.startIndex).toBeGreaterThan(50);
    expect(moved).toBe(0);
  });

  it('comes back where it was after being hidden, as a phone list does behind a thread', async () => {
    let rendered = 0;
    const { el, ref, scroll } = makeContainer(() => rendered);
    const { result, rerender } = renderHook(() => useWindowedList({
      containerRef: ref,
      itemCount: 500,
      enabled: true,
    }));
    rendered = result.current.endIndex - result.current.startIndex;
    rerender();
    scroll(20_000);
    await settle();
    const before = { ...result.current };
    expect(before.startIndex).toBeGreaterThan(100);

    // Hidden: no height, its scroll reset to 0, and a scroll event for it.
    el.clientHeight = 0;
    el.clientWidth = 0;
    act(() => resized());
    scroll(0);
    await settle();
    expect(result.current).toEqual(before);

    // Shown: the same rows, and its place back.
    el.clientHeight = VIEWPORT;
    el.clientWidth = 390;
    act(() => resized());
    await settle();
    expect(el.scrollTop).toBe(20_000);
    expect(result.current).toEqual(before);
  });
});
