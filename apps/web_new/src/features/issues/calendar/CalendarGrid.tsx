// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Calendar grid (parity/specs/issues.md §4, ISS-021/023). A sticky
// weekday header follows the profile's first day, then one row per
// visible week. Columns are seven with weekends shown and five without.

import type { IssueListItem } from "@open-dash/api-client";
import * as React from "react";

import { CalendarDay } from "./CalendarDay.js";
import { scrollContainerTowardPointer } from "./autoScroll.js";
import { weekdayLabelsForWeek, type CalendarCell, type CalendarWeek } from "./model.js";

export interface CalendarGridProps {
  weeks: readonly CalendarWeek[];
  weekdayLabels: readonly string[];
  rowsByDay: ReadonlyMap<string, IssueListItem[]>;
  totalsByDay: ReadonlyMap<string, number>;
  extraRowsByDay: ReadonlyMap<string, IssueListItem[]>;
  loadingDay: string | null;
  workspaceSlug: string;
  projectIdentifier: string;
  stateColors: ReadonlyMap<string, string>;
  stateMeta: ReadonlyMap<string, { name: string; group: string }>;
  highlightedId: string | null;
  narrow: boolean;
  canEdit: boolean;
  canDrag: boolean;
  canAddExisting: boolean;
  selectedDay: string | null;
  dropTarget: string | null;
  dragging: boolean;
  onSelect: (day: string) => void;
  onDragOver: (day: string) => void;
  onOpen: (issue: IssueListItem) => void;
  onEdit: (issue: IssueListItem) => void;
  onDelete: (issue: IssueListItem) => void;
  onDragStart: (issue: IssueListItem, event: React.PointerEvent<HTMLElement>) => void;
  onQuickAdd: (day: string, title: string) => void;
  onAddExisting: (day: string) => void;
  onLoadMore: (day: string) => void;
}

function Day({ cell, props }: { cell: CalendarCell; props: CalendarGridProps }): React.ReactElement {
  return (
    <CalendarDay
      cell={cell}
      rows={props.rowsByDay.get(cell.iso) ?? []}
      totalRows={props.totalsByDay.get(cell.iso) ?? props.rowsByDay.get(cell.iso)?.length ?? 0}
      workspaceSlug={props.workspaceSlug}
      projectIdentifier={props.projectIdentifier}
      stateColors={props.stateColors}
      stateMeta={props.stateMeta}
      highlightedId={props.highlightedId}
      narrow={props.narrow}
      canEdit={props.canEdit}
      canDrag={props.canDrag}
      canAddExisting={props.canAddExisting}
      selected={props.selectedDay === cell.iso}
      isDropTarget={props.dropTarget === cell.iso}
      onSelect={props.onSelect}
      onDragOver={props.onDragOver}
      onOpen={props.onOpen}
      onEdit={props.onEdit}
      onDelete={props.onDelete}
      onDragStart={props.onDragStart}
      onQuickAdd={props.onQuickAdd}
      onAddExisting={props.onAddExisting}
      onLoadMore={props.onLoadMore}
      extraRows={props.extraRowsByDay.get(cell.iso) ?? []}
      loadingMore={props.loadingDay === cell.iso}
    />
  );
}

export function CalendarGrid(props: CalendarGridProps): React.ReactElement {
  const firstWeek = props.weeks[0] ?? [];
  const columns = firstWeek.length || 7;
  const labels = firstWeek.length === 0 ? props.weekdayLabels : weekdayLabelsForWeek(firstWeek);
  const scrollRef = React.useRef<HTMLDivElement | null>(null);

  function handlePointerMove(event: React.PointerEvent<HTMLDivElement>): void {
    if (!props.dragging) return;
    const container = scrollRef.current;
    if (container === null) return;
    scrollContainerTowardPointer(container, event.clientY);
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="sticky top-0 z-10 bg-(--bg)">
        <div data-testid="calendar-weekdays" className="flex h-11 border-b border-(--border)">
          {labels.map((label) => (
            <div
              key={label}
              className="text-caption flex h-11 min-w-0 flex-1 items-center px-(--space-2) font-medium text-(--text-muted)"
              data-calendar-weekday={label}
            >
              {label}
            </div>
          ))}
        </div>
      </div>
      <div
        ref={scrollRef}
        data-testid="calendar-scroll"
        className="min-h-0 flex-1 overflow-y-auto"
        onPointerMove={handlePointerMove}
      >
        {/*
         * Rows have a min-content floor: a crowded day grows its week's
         * row instead of spilling its blocks and paging control into the
         * next week, where that week's day-number strip would paint over
         * the overflow and swallow its clicks (ISS-021). The 1fr ceiling
         * still stretches a short month to fill the viewport, and a taller
         * one overflows into the scrolling area above.
         */}
        <div
          data-testid="calendar-grid"
          className="grid h-full auto-rows-[minmax(min-content,1fr)]"
          style={{ gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))` }}
        >
          {props.weeks.flat().map((cell) => (
            <Day key={cell.iso} cell={cell} props={props} />
          ))}
        </div>
      </div>
    </div>
  );
}
