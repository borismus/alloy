import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';

/**
 * Render only the visible slice of a long scrolling list.
 *
 * A vault with ~1,300 conversations put every row in the DOM at once (13k
 * nodes), which cost ~1s on load and made each selection change reconcile the
 * whole list. Rows outside the window are replaced by top and bottom spacers.
 *
 * Every rendered row's height is remembered, and the spacers are built from
 * those heights, so a row scrolling out of the window is replaced by exactly
 * its own height. Rows that have never been rendered use one estimate,
 * measured from the first rows on screen.
 *
 * Deliberately inert for short lists (see `enabled`), so small vaults keep
 * today's behaviour — including the reorder animation, which needs the rows it
 * animates to be present.
 */

/** Fallback until real rows can be measured. */
const DEFAULT_ROW_HEIGHT = 84;

/** Rows rendered beyond each edge, absorbing fast scrolls and height drift. */
const DEFAULT_OVERSCAN = 8;

/** Sample size for the initial estimate — enough to average out variation. */
const MEASURE_SAMPLE = 10;

/** Ignore sub-pixel noise; only react to a materially different row height. */
const HEIGHT_EPSILON = 0.5;

export interface WindowedRange {
  /** First rendered index. */
  startIndex: number;
  /** One past the last rendered index. */
  endIndex: number;
  /** Spacer height standing in for rows before `startIndex`. */
  topPadding: number;
  /** Spacer height standing in for rows after `endIndex`. */
  bottomPadding: number;
}

interface Options {
  containerRef: React.RefObject<HTMLElement | null>;
  itemCount: number;
  /** False renders everything, making this hook a no-op. */
  enabled: boolean;
  overscan?: number;
  /**
   * A stable key per index (an item id), so a measured height stays with its
   * row when the list is filtered or reordered. Without it rows are keyed by
   * index.
   */
  keys?: readonly string[];
}

/** offsets[i] is the top of row i; offsets[itemCount] is the list height. */
function rowOffsets(
  itemCount: number,
  keys: readonly string[] | undefined,
  heights: Map<string, number>,
  estimate: number,
): Float64Array {
  const out = new Float64Array(itemCount + 1);
  for (let i = 0; i < itemCount; i++) {
    out[i + 1] = out[i] + (heights.get(keys?.[i] ?? String(i)) ?? Math.max(1, estimate));
  }
  return out;
}

/** First index i in a non-decreasing array with arr[i] > value. */
function upperBound(arr: Float64Array, value: number): number {
  let lo = 0;
  let hi = arr.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (arr[mid] <= value) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

export function useWindowedList({
  containerRef,
  itemCount,
  enabled,
  overscan = DEFAULT_OVERSCAN,
  keys,
}: Options): WindowedRange {
  const estimateRef = useRef(DEFAULT_ROW_HEIGHT);
  const calibratedRef = useRef(false);
  const heightsRef = useRef(new Map<string, number>());
  const widthRef = useRef<number | undefined>(undefined);
  const frameRef = useRef<number | null>(null);
  const [range, setRange] = useState({ start: 0, end: itemCount });
  // Bumped when the first estimate lands, so the spacers pick it up.
  const [, setEstimateVersion] = useState(0);

  // The rows in the DOM: the range clamped to the current list.
  const start = enabled ? Math.min(range.start, Math.max(0, itemCount - 1)) : 0;
  const end = enabled ? Math.min(range.end, itemCount) : itemCount;

  // Scroll and resize handlers read the keys of the latest render.
  const keysRef = useRef(keys);
  useLayoutEffect(() => {
    keysRef.current = keys;
  }, [keys]);

  // Where the list was last scrolled to while on screen. Hiding it (a phone
  // showing a thread over it) resets its scroll to 0 and fires a scroll event;
  // without this, Back found the window moved to the top rows under the old
  // offset, a dozen rows from where it was left.
  const lastTopRef = useRef(0);
  const hiddenRef = useRef(false);

  const recompute = useCallback(() => {
    const el = containerRef.current;
    // Hidden: nothing is on screen, so keep the window it had.
    if (!el || el.clientHeight === 0) return;
    // Strictly a window: the rendered range tracks the scroll position and
    // never spans to an off-screen index. Anchoring it to something far away
    // (an out-of-view selection, say) would render everything in between and
    // defeat the whole point.
    const offs = rowOffsets(itemCount, keysRef.current, heightsRef.current, estimateRef.current);
    const first = Math.max(0, upperBound(offs, el.scrollTop) - 1);
    const last = Math.min(itemCount, upperBound(offs, el.scrollTop + el.clientHeight));
    const nextStart = Math.min(Math.max(0, first - overscan), Math.max(0, itemCount - 1));
    const nextEnd = Math.min(itemCount, last + overscan);
    setRange(prev => (prev.start === nextStart && prev.end === nextEnd ? prev : { start: nextStart, end: nextEnd }));
  }, [containerRef, itemCount, overscan]);

  // Measure the rows on screen after every render. Measure each row's *pitch*
  // (its top to the next row's top) rather than its own height: rows carry a
  // bottom margin, which offsetHeight excludes, and under-counting even 8px per
  // row compounds over a thousand rows into a list whose end cannot be
  // scrolled to.
  //
  // The top spacer is the sum of the remembered heights of the rows before the
  // window. When a row scrolls out of the window it is replaced by exactly the
  // height it was rendered at, so the content under the finger does not move.
  // A single estimate for every row did move it, by the difference between
  // that row and the estimate. Search results, where only some rows carry a
  // snippet, made that jump large enough to send an iOS fling racing ahead.
  //
  // Measuring only records heights; it never drives a render. The next scroll
  // reads them, which is exactly when a row leaves the window. Letting
  // measurements re-render once looped forever ("Maximum update depth
  // exceeded") when heights varied between windows.
  //
  // The estimate for never-rendered rows is set once (and again after a width
  // change): changing it would resize the top spacer under a range chosen with
  // the old value, which on iOS once ended a fling on a blank screen.
  // No dependency list: it must see every render's rows. Its one state update
  // is guarded to once per calibration.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useLayoutEffect(() => {
    if (!enabled) return;
    const el = containerRef.current;
    if (!el || el.clientHeight === 0) return; // Hidden: every row measures 0.
    const rows = el.querySelectorAll<HTMLElement>('[data-item-id]');
    if (rows.length === 0) return;
    // The sidebar's reorder animation offsets rows with a transform, which
    // getBoundingClientRect includes. Keep the last good heights until it ends.
    if (Array.from(rows).some(row => row.style?.transform)) return;

    const tops = Array.from(rows, row => row.getBoundingClientRect().top);
    const pitches = tops.slice(1).map((top, i) => top - tops[i]);
    // The last row has no successor: use its height plus the gap the row
    // before it showed below its own height.
    const gap = rows.length > 1 ? pitches[pitches.length - 1] - rows[rows.length - 2].offsetHeight : 0;
    pitches.push(rows[rows.length - 1].offsetHeight + Math.max(0, gap));

    const heights = heightsRef.current;
    pitches.forEach((pitch, i) => {
      if (pitch <= 0) return;
      const key = keys?.[start + i] ?? String(start + i);
      // The last row's pitch is inferred, so it only fills a gap; a pitch
      // measured against a following row is exact and is kept.
      if (i === pitches.length - 1 && heights.has(key)) return;
      heights.set(key, pitch);
    });

    if (!calibratedRef.current) {
      const sample = pitches.slice(0, MEASURE_SAMPLE).filter(p => p > 0);
      if (sample.length > 0) {
        calibratedRef.current = true;
        const estimate = sample.reduce((a, b) => a + b, 0) / sample.length;
        if (Math.abs(estimate - estimateRef.current) > HEIGHT_EPSILON) {
          estimateRef.current = estimate;
          recompute();
          // Once per calibration (guarded above), so it cannot loop: the
          // spacers must be redrawn with the estimate the range now uses.
          setEstimateVersion(v => v + 1);
        }
      }
    }
  });

  useEffect(() => {
    if (!enabled) {
      // Functional + identity-preserving: this effect can re-run for reasons
      // outside our control, and handing React a fresh object with identical
      // fields would schedule another render every time, forever.
      setRange(prev => (prev.start === 0 && prev.end === itemCount
        ? prev
        : { start: 0, end: itemCount }));
      return;
    }
    const el = containerRef.current;
    if (!el) return;

    // Coalesce scroll bursts into one update per frame.
    const onScroll = () => {
      if (el.clientHeight === 0) return;
      lastTopRef.current = el.scrollTop;
      if (frameRef.current != null) return;
      frameRef.current = requestAnimationFrame(() => {
        frameRef.current = null;
        recompute();
      });
    };

    recompute();
    el.addEventListener('scroll', onScroll, { passive: true });
    const observer = new ResizeObserver(() => {
      if (el.clientHeight === 0) {
        hiddenRef.current = true;
        return;
      }
      if (hiddenRef.current) {
        // Shown again, over the same rows and spacers: back where it was.
        hiddenRef.current = false;
        if (el.scrollTop !== lastTopRef.current) el.scrollTop = lastTopRef.current;
      }
      // A width change (rotation, sidebar resize) re-wraps titles, so every
      // remembered height is stale. A height change (the software keyboard)
      // changes none of them.
      if (el.clientWidth !== widthRef.current) {
        if (widthRef.current !== undefined) {
          heightsRef.current.clear();
          calibratedRef.current = false;
        }
        widthRef.current = el.clientWidth;
      }
      recompute();
    });
    observer.observe(el);
    return () => {
      el.removeEventListener('scroll', onScroll);
      observer.disconnect();
      if (frameRef.current != null) {
        cancelAnimationFrame(frameRef.current);
        frameRef.current = null;
      }
    };
  }, [containerRef, enabled, itemCount, recompute]);

  if (!enabled) {
    return { startIndex: 0, endIndex: itemCount, topPadding: 0, bottomPadding: 0 };
  }

  const offs = rowOffsets(itemCount, keys, heightsRef.current, estimateRef.current);
  return {
    startIndex: start,
    endIndex: end,
    topPadding: offs[start],
    bottomPadding: Math.max(0, offs[itemCount] - offs[end]),
  };
}
