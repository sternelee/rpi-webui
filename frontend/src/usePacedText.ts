import { useEffect, useRef, useState } from "react";

/**
 * Freehand-style streaming reveal.
 *
 * Live assistant text is shown at a pace a person can read instead of in the
 * bursts it arrives in: a steady flow of characters, a little behind the
 * stream. The further behind it gets, the faster it catches up (about
 * `catchup` seconds), within a floor and a ceiling. History, reduced-motion
 * users, and content that was replaced rather than appended are shown at once.
 */
export const STREAM_PACE = { min: 45, max: 900, catchup: 1.2 } as const;

/** Progress survives a streaming row being remounted mid-answer. */
const progress = new Map<string, number>();

function remember(key: string | undefined, shown: number) {
  if (!key) return;
  progress.set(key, shown);
  while (progress.size > 200) {
    const oldest = progress.keys().next().value;
    if (oldest === undefined) break;
    progress.delete(oldest);
  }
}

function reducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

export function usePacedText(
  raw: string,
  active: boolean,
  key?: string,
): string {
  const initial = useRef<{
    raw: string;
    committed: string;
    shown: number;
    budget: number;
    raf: number;
    last: number;
  } | null>(null);
  if (!initial.current) {
    // A live answer starts from the first character, like Freehand's paced
    // `feed()`. A row mounted after the fact (history) is shown at once.
    const prior = key ? progress.get(key) : undefined;
    const start =
      active && !reducedMotion()
        ? Math.min(prior ?? 0, raw.length)
        : raw.length;
    initial.current = {
      raw,
      committed: raw,
      shown: start,
      budget: 0,
      raf: 0,
      last: 0,
    };
  }
  const state = initial.current;
  const [shown, setShown] = useState(() =>
    active ? raw.slice(0, state.shown) : raw,
  );
  const activeRef = useRef(active);

  useEffect(() => {
    const s = state;
    s.raw = raw;
    activeRef.current = active;

    const finish = () => {
      if (s.raf) {
        cancelAnimationFrame(s.raf);
        s.raf = 0;
      }
      if (key) progress.delete(key);
      s.committed = raw;
      s.shown = raw.length;
      s.budget = 0;
      s.last = 0;
      setShown(raw);
    };

    // Replayed history, stopped runs and reduced motion show the full text.
    if (!active || reducedMotion()) {
      finish();
      return;
    }

    // A replaced message (edit/rewind) is not replayed as fake typing.
    if (!raw.startsWith(s.committed)) {
      finish();
      return;
    }

    s.committed = raw;
    if (raw.length < s.shown) {
      s.shown = raw.length;
      remember(key, s.shown);
      setShown(raw);
      return;
    }
    if (s.shown >= raw.length) {
      if (key && s.shown === raw.length) {
        // Caught up; keep progress only while the stream stays open.
        remember(key, s.shown);
      }
      return;
    }

    const tick = (now: number) => {
      s.raf = 0;
      const target = s.raw;
      if (!activeRef.current || !target.startsWith(s.committed)) {
        finish();
        return;
      }
      // A frame long in coming (background tab) does not become a burst.
      const dt = s.last ? Math.min(now - s.last, 100) : 1000 / 60;
      s.last = now;
      const behind = target.length - s.shown;
      if (behind > 0) {
        const speed = Math.min(
          STREAM_PACE.max,
          Math.max(STREAM_PACE.min, behind / STREAM_PACE.catchup),
        );
        s.budget += (speed * dt) / 1000;
        const step = Math.floor(s.budget);
        if (step > 0) {
          s.budget -= step;
          let next = Math.min(s.shown + step, target.length);
          // Never split a surrogate pair into half a character.
          if (next < target.length && /[\uD800-\uDBFF]/.test(target[next - 1]))
            next += 1;
          s.shown = next;
          remember(key, next);
          setShown(target.slice(0, next));
        }
      }
      if (s.shown < target.length && activeRef.current) {
        s.raf = requestAnimationFrame(tick);
      } else {
        s.last = 0;
      }
    };

    if (!s.raf) {
      s.last = 0;
      s.raf = requestAnimationFrame(tick);
    }
  }, [raw, active, key]);

  useEffect(
    () => () => {
      const s = state;
      if (s.raf) {
        cancelAnimationFrame(s.raf);
        // Reset so a StrictMode effect replay can schedule a fresh frame.
        s.raf = 0;
        s.last = 0;
      }
    },
    [state],
  );

  return active ? shown : raw;
}
