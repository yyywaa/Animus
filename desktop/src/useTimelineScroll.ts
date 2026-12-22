import { useCallback, useEffect, useLayoutEffect, useRef } from "react";
import type { ChatTurnItem } from "./components/ChatPane";

const TOP_LOAD_THRESHOLD_PX = 120;

interface UseTimelineScrollOptions {
  items: ChatTurnItem[];
  isStreaming: boolean;
  hasOlder?: boolean;
  loadingOlder?: boolean;
  onLoadOlder?: () => void;
}

/**
 * Manages chat timeline scrolling:
 * - Auto-scrolls to bottom when new tail messages arrive or stream updates.
 * - Auto-triggers `onLoadOlder` when the user scrolls near the top.
 * - Preserves visual scroll position via scrollHeight delta when older items are prepended.
 */
export function useTimelineScroll({
  items,
  isStreaming,
  hasOlder,
  loadingOlder,
  onLoadOlder,
}: UseTimelineScrollOptions) {
  const containerRef = useRef<HTMLDivElement>(null);
  const bottomRef = useRef<HTMLDivElement>(null);
  const anchorRef = useRef<{ prevScrollHeight: number; prevScrollTop: number } | null>(null);
  const prevFirstIdRef = useRef<string | undefined>(undefined);
  const prevLengthRef = useRef<number>(0);

  const firstId = items[0]?.id;
  const lastItem = items[items.length - 1];
  const tailSignal = `${lastItem?.id ?? ""}:${lastItem?.text.length ?? 0}:${lastItem?.toolLog?.length ?? 0}:${isStreaming}`;

  // Restore scroll position cleanly before paint when older items were prepended.
  useLayoutEffect(() => {
    const el = containerRef.current;
    const anchor = anchorRef.current;
    const prepended =
      Boolean(anchor) &&
      items.length > prevLengthRef.current &&
      firstId !== prevFirstIdRef.current;

    if (el && anchor && prepended) {
      const delta = el.scrollHeight - anchor.prevScrollHeight;
      if (delta > 0) {
        el.scrollTop = anchor.prevScrollTop + delta;
      }
      anchorRef.current = null;
    } else if (!loadingOlder && anchor) {
      anchorRef.current = null;
    }

    prevFirstIdRef.current = firstId;
    prevLengthRef.current = items.length;
  }, [firstId, items.length, loadingOlder]);

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [tailSignal]);

  const triggerLoadOlder = useCallback(() => {
    if (!hasOlder || loadingOlder || !onLoadOlder) return;
    const el = containerRef.current;
    if (el) {
      anchorRef.current = {
        prevScrollHeight: el.scrollHeight,
        prevScrollTop: el.scrollTop,
      };
    }
    onLoadOlder();
  }, [hasOlder, loadingOlder, onLoadOlder]);

  const handleScroll = useCallback(() => {
    const el = containerRef.current;
    if (!el || !hasOlder || loadingOlder || !onLoadOlder) return;
    if (el.scrollTop <= TOP_LOAD_THRESHOLD_PX) {
      triggerLoadOlder();
    }
  }, [hasOlder, loadingOlder, onLoadOlder, triggerLoadOlder]);

  return {
    containerRef,
    bottomRef,
    handleScroll,
    triggerLoadOlder,
  };
}
