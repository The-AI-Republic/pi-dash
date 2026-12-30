// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { useVirtualizer } from "@tanstack/react-virtual";
import * as React from "react";
import { cn } from "../lib/cn";

export interface VirtualListProps<T> {
  items: T[];
  /** Fixed row height, or per-row estimate for variable rows. */
  estimateSize: number | ((index: number) => number);
  /** Stable key per row; used for row identity across scrolls. */
  getKey: (item: T, index: number) => string | number;
  renderRow: (item: T, index: number) => React.ReactNode;
  /** Rows rendered past each viewport edge. */
  overscan?: number;
  /** Accessible name for the scroll region. */
  label: string;
  className?: string;
  /**
   * Content after the virtualized rows, still inside the scroll region.
   * Pagination sentinels belong here: a footer can only intersect once the
   * reader reaches the end, while a sibling of the scroller is visible
   * immediately and would page through the whole list on mount.
   */
  footer?: React.ReactNode;
  /** Handle for revealing a row by index when it is outside the window. */
  listRef?: React.Ref<VirtualListHandle> | undefined;
}

export interface VirtualListHandle {
  /** Scroll a row into view; indexes outside the list are clamped. */
  scrollToIndex: (index: number) => void;
}

const containerClasses = "relative overflow-auto";

export function VirtualList<T>({
  items,
  estimateSize,
  getKey,
  renderRow,
  overscan = 4,
  label,
  className,
  footer,
  listRef,
}: VirtualListProps<T>): React.ReactElement {
  const parentRef = React.useRef<HTMLDivElement>(null);
  const estimate = React.useCallback(
    (index: number) => (typeof estimateSize === "number" ? estimateSize : estimateSize(index)),
    [estimateSize]
  );
  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => parentRef.current,
    estimateSize: estimate,
    overscan,
  });
  const virtualItems = virtualizer.getVirtualItems();
  React.useImperativeHandle(
    listRef,
    () => ({ scrollToIndex: (index: number) => virtualizer.scrollToIndex(index, { align: "auto" }) }),
    [virtualizer]
  );
  return (
    <div ref={parentRef} role="region" aria-label={label} className={cn(containerClasses, className)}>
      <div style={{ height: virtualizer.getTotalSize(), position: "relative", width: "100%" }}>
        {virtualItems.map((virtualRow) => {
          const item = items[virtualRow.index];
          if (item === undefined) return null;
          return (
            <div
              key={getKey(item, virtualRow.index)}
              data-index={virtualRow.index}
              // Rows can grow after mount (inline sub-issue expansion), so
              // measured height, not the estimate, owns their offsets.
              ref={virtualizer.measureElement}
              style={{
                position: "absolute",
                top: 0,
                left: 0,
                width: "100%",
                transform: `translateY(${virtualRow.start}px)`,
              }}
            >
              {renderRow(item, virtualRow.index)}
            </div>
          );
        })}
      </div>
      {footer}
    </div>
  );
}
