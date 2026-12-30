// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
// Cycles area barrel (NEWFRONT-859 seeds it with the member-timezone
// date display; slice A extends it with the route shell and states;
// slice B adds the list body, rows, search, peek, and share helpers;
// slice C adds the list filters, menu, chips, and predicate; slice E
// adds the row menu, delete/archive dialogs and mutations, the menu
// model, and the finished read-only notice; slice F adds the detail
// trail and its addresses; slice G adds the detail sidebar, its dates,
// progress, toggle, skeleton, state and queries; slice H adds
// favorites, transfer, the hero, and the workspace upsell).
export { cycleDetailKeys, cycleDetailQueryOptions, useCycleDetail } from "./api/cycleDetail.js";
export {
  CYCLE_FAVORITE_ADDED_TITLE,
  CYCLE_FAVORITE_ADDING_TITLE,
  CYCLE_FAVORITE_FAILED_TITLE,
  CYCLE_FAVORITE_REMOVED_TITLE,
  CYCLE_FAVORITE_REMOVING_TITLE,
  flipCycleFavorite,
  flipCycleFavoriteInList,
  useCycleFavorite,
  type CycleFavoriteTarget,
} from "./api/cycleFavorite.js";
export {
  CYCLE_TRANSFER_FAILED_TITLE,
  CYCLE_TRANSFERRED_LINE,
  CYCLE_TRANSFERRED_TITLE,
  cycleTransferListsKey,
  useTransferCycleWork,
  type CycleTransferTarget,
} from "./api/cycleTransfer.js";
export {
  CYCLE_ARCHIVE_FAILED_LINE,
  CYCLE_ARCHIVE_FAILED_TITLE,
  CYCLE_ARCHIVE_LINE,
  CYCLE_ARCHIVE_TITLE,
  CYCLE_DELETED_TITLE,
  CYCLE_DELETE_FAILED_LINE,
  CYCLE_DELETE_FAILED_TITLE,
  CYCLE_PERMISSION_TITLE,
  CYCLE_RESTORED_LINE,
  CYCLE_RESTORED_TITLE,
  CYCLE_RESTORE_FAILED_LINE,
  CYCLE_RESTORE_FAILED_TITLE,
  useArchiveCycle,
  useDeleteCycle,
  useRestoreCycle,
  type CycleMutation,
  type CycleMutationTarget,
} from "./api/cycleMutations.js";
export {
  resetCycleFilterStore,
  useCycleFilterStore,
  useCycleListFilter,
  type CycleListFilter,
} from "./api/filterStore.js";
export {
  invalidateAfterCycleTransfer,
  invalidateAfterCycleWrite,
  invalidateArchivedCycleReads,
  invalidateCycleLists,
  invalidateCycleReads,
} from "./api/invalidate.js";
export { cycleKeys } from "./api/keys.js";
export { archivedCyclesQueryOptions, cyclesListQueryOptions } from "./api/queries.js";
export { resetCycleSearchStore, useCycleSearchStore } from "./api/searchStore.js";
export { useCycleAnalyticsTab, useCycleSidebarCollapsed } from "./api/cycleSidebarState.js";
export { cycleAnalyticsQueryOptions, cycleProgressQueryOptions } from "./api/sidebarQueries.js";
export {
  CYCLE_MEMBER_DATES_LABEL,
  CycleMemberDates,
  CycleMemberDatesFrame,
  type CycleMemberDateRange,
} from "./components/CycleMemberDates.js";
export { CycleArchiveDialog, type CycleArchiveDialogProps } from "./components/CycleArchiveDialog.js";
export { CycleDateSpan, type CycleDateSpanProps } from "./components/CycleDateSpan.js";
export { CycleDeleteDialog, type CycleDeleteDialogProps } from "./components/CycleDeleteDialog.js";
export { CycleDetailCrumbs, type CycleDetailCrumbsProps } from "./components/CycleDetailCrumbs.js";
export { CycleFavoriteStar, type CycleFavoriteStarProps } from "./components/CycleFavoriteStar.js";
export { CyclePaletteEntries, type CyclePaletteEntriesProps } from "./components/CyclePaletteEntries.js";
export { CycleTransferAction, type CycleTransferActionProps } from "./components/CycleTransferAction.js";
export {
  CYCLE_TRANSFER_NO_MATCH,
  CYCLE_TRANSFER_NO_TARGET,
  CYCLE_TRANSFER_SEARCH_PLACEHOLDER,
  CYCLE_TRANSFER_TITLE,
  CycleTransferDialog,
  type CycleTransferDialogProps,
} from "./components/CycleTransferDialog.js";
export { ActiveCycleHero, type ActiveCycleHeroProps } from "./components/ActiveCycleHero.js";
export { HeroBreakdownCard, type HeroBreakdownCardProps } from "./components/HeroBreakdownCard.js";
export { HeroBurndownCard, type HeroBurndownCardProps } from "./components/HeroBurndownCard.js";
export { HeroProgressCard, type HeroProgressCardProps } from "./components/HeroProgressCard.js";
export { NoActiveCycle, type NoActiveCycleProps } from "./components/NoActiveCycle.js";
export {
  ACTIVES_BENEFITS,
  ACTIVES_PRICING_HREF,
  ACTIVES_SNAPSHOTS_HEADING,
  ACTIVES_UPGRADE_LABEL,
  WorkspaceActivesUpsell,
} from "./components/WorkspaceActivesUpsell.js";
export { CycleDetailGate, type CycleDetailGateProps } from "./components/CycleDetailGate.js";
export { CycleDetailSidebar, type CycleDetailSidebarProps } from "./components/CycleDetailSidebar.js";
export { CycleFilterChips, type CycleFilterChipsProps } from "./components/CycleFilterChips.js";
export {
  CYCLE_FILTER_DIMENSIONS,
  CycleFilterMenu,
  focusFirstCalendarDay,
  type CycleFilterMenuProps,
} from "./components/CycleFilterMenu.js";
export { CycleGoneAway, type CycleGoneAwayProps } from "./components/CycleGoneAway.js";
export { CycleGroup, type CycleGroupProps } from "./components/CycleGroup.js";
export { CycleListLayoutMenu, type CycleListLayoutMenuProps } from "./components/CycleListLayoutMenu.js";
export { CyclePeekPanel, type CyclePeekPanelProps } from "./components/CyclePeekPanel.js";
export { CycleProgressRing, type CycleProgressRingProps } from "./components/CycleProgressRing.js";
export { CycleRow, type CycleRowProps } from "./components/CycleRow.js";
export { CycleRowMenu, type CycleRowMenuProps } from "./components/CycleRowMenu.js";
export {
  CYCLE_DATES_EMPTY_LABEL,
  CYCLE_DATES_UPDATED_TITLE,
  CycleSidebarDates,
  type CycleSidebarDatesProps,
} from "./components/CycleSidebarDates.js";
export { CycleSidebarProgress, type CycleSidebarProgressProps } from "./components/CycleSidebarProgress.js";
export { CycleSidebarSkeleton, type CycleSidebarSkeletonProps } from "./components/CycleSidebarSkeleton.js";
export {
  CYCLE_SIDEBAR_COLLAPSE_LABEL,
  CYCLE_SIDEBAR_EXPAND_LABEL,
  CycleSidebarToggle,
  type CycleSidebarToggleProps,
} from "./components/CycleSidebarToggle.js";
export { FinishedCycleNotice, type FinishedCycleNoticeProps } from "./components/FinishedCycleNotice.js";
export { CyclesFeatureGate, type CyclesFeatureGateProps } from "./components/CyclesFeatureGate.js";
export { CyclesListBody, type CyclesListBodyProps } from "./components/CyclesListBody.js";
export { CyclesListHeader, type CyclesListHeaderProps } from "./components/CyclesListHeader.js";
export { CyclesListScreen, type CyclesListScreenProps } from "./components/CyclesListScreen.js";
export { CyclesListSkeleton } from "./components/CyclesListSkeleton.js";
export { CyclesLoadError, type CyclesLoadErrorProps } from "./components/CyclesLoadError.js";
export { CyclesNoMatch, type CyclesNoMatchProps, type CyclesNoMatchVariant } from "./components/CyclesNoMatch.js";
export { CyclesSearchBox, type CyclesSearchBoxProps } from "./components/CyclesSearchBox.js";
export { CyclesZeroState, type CyclesZeroStateProps } from "./components/CyclesZeroState.js";
export {
  CYCLE_LIST_TAB_KEY,
  CreateCycleDialog,
  UpdateCycleDialog,
  type CreateCycleDialogProps,
  type CycleProjectRef,
  type UpdateCycleDialogProps,
} from "./dialog/CycleDialog.js";
export {
  CYCLE_OVERLAP_TITLE,
  cycleDaysComplete,
  cycleDaysUnchanged,
  cycleFailureMessage,
  cycleFormDays,
  cycleOverlapMessage,
  needsCycleDateCheck,
  validateCycleRange,
  type CyclePayloadDays,
  type CycleStoredDays,
} from "./dialog/cycleRange.js";
export { CYCLE_TITLE_MAX_LENGTH, validateCycleTitle } from "./dialog/cycleTitle.js";
export {
  cycleCoversToday,
  cycleSpanModel,
  formatCycleSpanText,
  formatOffsetChip,
  formatZoneDay,
  instantToProjectDate,
  instantZoneDay,
  projectOffsetChip,
  projectToday,
  resolveViewerTimeZone,
  zoneOffsetMinutes,
  type CycleSpanModel,
  type ZoneDay,
} from "./lib/cycleDates.js";
export {
  CYCLE_GROUP_HEADINGS,
  groupOfCycle,
  lifecycleLabel,
  lifecycleTone,
  type CycleListGroup,
} from "./lib/cycleGroups.js";
export {
  countCycleFilters,
  CYCLE_FILTER_CHIP_LABELS,
  CYCLE_FILTER_SECTION_TITLES,
  CYCLE_FILTER_STATUS_VALUES,
  EMPTY_CYCLE_FILTERS,
  hasCycleFilters,
  makeCycleFilter,
  parseCycleDateEntry,
  type CycleDateEntry,
  type CycleDateFilterDimension,
  type CycleFilterDimension,
  type CycleListFilters,
} from "./lib/cycleFilters.js";
export { parseCyclesListSearch } from "./lib/cycleListSearch.js";
export {
  CYCLE_LIST_LAYOUT_OPTIONS,
  CYCLE_LIST_LAYOUTS,
  DEFAULT_CYCLE_LIST_LAYOUT,
  cycleListLayoutLabel,
  isCycleListLayout,
  parseCycleListLayout,
  type CycleListLayout,
} from "./lib/cycleListLayout.js";
export {
  CYCLE_ARCHIVE_GATE_HINT,
  cycleMenuEntries,
  isCycleArchived,
  isCycleFinished,
  type CycleMenuEntry,
  type CycleMenuEntryId,
} from "./lib/cycleMenu.js";
export { selectCycleMemberDirectory, UNKNOWN_CYCLE_MEMBER, type CycleMemberEntry } from "./lib/cycleMembers.js";
export {
  canTransferFromBanner,
  canTransferFromRow,
  isTransferableStatus,
  isTransferArchived,
  isTransferSnapshotEmpty,
  transferableWorkCount,
  transferStatusPill,
  transferTargetOptions,
  type TransferableCycle,
} from "./lib/cycleTransfer.js";
export {
  cycleProgressCounts,
  cycleProgressPercent,
  type CycleProgressCounts,
  type CycleProgressInput,
} from "./lib/cycleProgress.js";
export { filterCyclesByQuery, matchesCycleQuery } from "./lib/cycleSearch.js";
export {
  BREAKDOWN_FILTER_STEMS,
  breakdownEntryActive,
  breakdownTabKey,
  completionChartPoints,
  CYCLE_BREAKDOWN_TABS,
  CYCLE_PROGRESS_EMPTY_TEXT,
  CYCLE_PROGRESS_MEASURES,
  CYCLE_SIDEBAR_COLLAPSED_KEY,
  cycleProgressChartVisible,
  cycleProgressEmptyText,
  DEFAULT_BREAKDOWN_TAB,
  measureLabel,
  pointsPairText,
  progressGrandTotal,
  progressShare,
  readBreakdownTab,
  readSidebarCollapsed,
  selectAssigneeRows,
  selectLabelRows,
  selectStateGroupRows,
  showProgressMeasure,
  showPointsRow,
  toggleBreakdownCondition,
  workItemsPairText,
  writeBreakdownTab,
  writeSidebarCollapsed,
  type CycleBreakdownTab,
  type CycleDistributionRow,
  type CyclePointsSnapshot,
  type CycleProgressMeasure,
  type CycleStateGroupRow,
  type SidebarFlagStorage,
} from "./lib/cycleSidebar.js";
export {
  CYCLES_CRUMB,
  cycleDetailPath,
  cyclesFeatureHref,
  cyclesListHref,
  cyclesTitle,
  isCycleGoneAway,
  projectIssuesHref,
  resolveCyclesBody,
  switchCycleTarget,
  type CyclesBodyInput,
  type CyclesBodyState,
} from "./lib/cycleScreen.js";
export {
  CYCLE_LINK_COPIED_TITLE,
  CYCLE_LINK_COPY_FAILED_TITLE,
  CYCLE_OPEN_NEW_TAB_FAILED_TITLE,
  copyCycleLink,
  openCycleInNewTab,
} from "./lib/cycleShare.js";
export { formatMemberDate } from "./lib/memberDates.js";
export {
  buildCycleCreateCommand,
  CYCLE_CREATE_COMMAND_ID,
  CYCLE_CREATE_SEQUENCE,
  CYCLE_CREATE_TITLE,
  type CycleCreateCommandContext,
} from "./palette/cycleCommands.js";
export { CyclesPaletteEntries, type CyclesPaletteEntriesProps } from "./palette/CyclesPaletteEntries.js";
