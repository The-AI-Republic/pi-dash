// Copyright (c) Open Dash contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.
import { describe, expect, it } from "vitest";

import { richFiltersParam, splitDateConditions, withRichFilters } from "./query.js";

describe("richFiltersParam", () => {
  it("omits an empty expression", () => {
    expect(richFiltersParam({})).toBeNull();
  });

  it("serializes leaves, AND and negation", () => {
    expect(richFiltersParam({ priority__in: "urgent" })).toBe('{"priority__in":"urgent"}');
    expect(richFiltersParam({ and: [{ priority__in: "urgent" }, { not: { state_id__in: ["a"] } }] })).toBe(
      '{"and":[{"priority__in":"urgent"},{"not":{"state_id__in":["a"]}}]}'
    );
  });
});

describe("withRichFilters", () => {
  it("leaves the query untouched for an empty expression", () => {
    const query = { perPage: 50 };
    expect(withRichFilters(query, {})).toBe(query);
  });

  it("adds the filters parameter beside existing ones", () => {
    expect(withRichFilters({ perPage: 50, filters: { state: "todo" } }, { priority__in: "urgent" })).toEqual({
      perPage: 50,
      filters: { state: "todo", filters: '{"priority__in":"urgent"}' },
    });
  });
});

describe("date conditions travel as legacy list parameters", () => {
  it("moves a preset out of the JSON tree and into the bare date parameter", () => {
    expect(withRichFilters({ perPage: 50 }, { start_date__exact: "1_weeks;after;fromnow" })).toEqual({
      perPage: 50,
      filters: { start_date: "1_weeks;after;fromnow" },
    });
  });

  it("keeps the remaining conditions in JSON beside the date parameter", () => {
    const query = withRichFilters(
      {},
      { and: [{ priority__in: "urgent" }, { target_date__exact: "2_weeks;after;fromnow" }] }
    );
    expect(query.filters).toEqual({ filters: '{"priority__in":"urgent"}', target_date: "2_weeks;after;fromnow" });
  });

  it("leaves an exact custom day in the JSON tree as an exact leaf", () => {
    expect(withRichFilters({}, { target_date__exact: "2026-02-10" })).toEqual({
      filters: { filters: '{"target_date__exact":"2026-02-10"}' },
    });
  });

  it("leaves a custom range in the JSON tree unchanged", () => {
    expect(withRichFilters({ perPage: 10 }, { start_date__range: "2026-01-01,2026-01-31" })).toEqual({
      perPage: 10,
      filters: { filters: '{"start_date__range":"2026-01-01,2026-01-31"}' },
    });
  });

  it("splits a mixed value into a preset parameter and a custom JSON leaf", () => {
    expect(
      withRichFilters(
        {},
        { and: [{ priority__in: "urgent" }, { start_date__exact: ["2026-02-10", "1_weeks;after;fromnow"] }] }
      )
    ).toEqual({
      filters: {
        filters: '{"and":[{"priority__in":"urgent"},{"start_date__exact":"2026-02-10"}]}',
        start_date: "1_weeks;after;fromnow",
      },
    });
    expect(
      withRichFilters({}, { start_date__range: ["1_months;after;fromnow", "2026-02-01", "2026-02-10"] }).filters
    ).toEqual({ filters: '{"start_date__range":"2026-02-01,2026-02-10"}', start_date: "1_months;after;fromnow" });
  });

  it("forwards one open custom bound as the bare date entry with nothing left in JSON", () => {
    expect(withRichFilters({ perPage: 10 }, { start_date__exact: "2026-02-10;after" })).toEqual({
      perPage: 10,
      filters: { start_date: "2026-02-10;after" },
    });
    expect(withRichFilters({}, { target_date__exact: "2026-02-10;before" })).toEqual({
      filters: { target_date: "2026-02-10;before" },
    });
  });

  it("combines a preset with an open custom bound on the bare parameter only", () => {
    expect(
      withRichFilters(
        {},
        { and: [{ priority__in: "urgent" }, { start_date__exact: ["1_weeks;after;fromnow", "2026-02-10;after"] }] }
      ).filters
    ).toEqual({ filters: '{"priority__in":"urgent"}', start_date: "1_weeks;after;fromnow,2026-02-10;after" });
    expect(
      splitDateConditions({ and: [{ start_date__exact: ["2_months;after;fromnow", "2026-02-20;before"] }] }).dates
    ).toEqual({ start_date: ["2_months;after;fromnow", "2026-02-20;before"] });
  });

  it("leaves a backward relative window in the JSON tree, where its direction survives", () => {
    expect(withRichFilters({}, { and: [{ target_date__exact: "1_weeks;before;fromnow" }] })).toEqual({
      filters: { filters: '{"target_date__exact":"1_weeks;before;fromnow"}' },
    });
  });

  it("collapses a single remaining child and drops an emptied tree", () => {
    expect(
      splitDateConditions({ and: [{ priority__in: "urgent" }, { start_date__exact: "1_weeks;after;fromnow" }] })
    ).toEqual({
      expression: { priority__in: "urgent" },
      dates: { start_date: ["1_weeks;after;fromnow"] },
    });
    expect(splitDateConditions({ and: [{ start_date__exact: "1_weeks;after;fromnow" }] })).toEqual({
      expression: {},
      dates: { start_date: ["1_weeks;after;fromnow"] },
    });
    expect(
      splitDateConditions({
        and: [{ start_date__exact: "1_weeks;after;fromnow" }, { target_date__exact: "2_weeks;after;fromnow" }],
      })
    ).toEqual({
      expression: {},
      dates: { start_date: ["1_weeks;after;fromnow"], target_date: ["2_weeks;after;fromnow"] },
    });
  });

  it("keeps a negated date condition in the tree instead of flipping it positive", () => {
    expect(
      splitDateConditions({
        and: [{ not: { priority__in: "urgent" } }, { not: { start_date__exact: "1_weeks;after;fromnow" } }],
      })
    ).toEqual({
      expression: {
        and: [{ not: { priority__in: "urgent" } }, { not: { start_date__exact: "1_weeks;after;fromnow" } }],
      },
      dates: {},
    });
    expect(withRichFilters({}, { not: { target_date__exact: "2_weeks;after;fromnow" } }).filters).toEqual({
      filters: '{"not":{"target_date__exact":"2_weeks;after;fromnow"}}',
    });
  });

  it("keeps deep date buckets", () => {
    expect(
      splitDateConditions({
        and: [
          { start_date__exact: "1_weeks;after;fromnow" },
          { and: [{ start_date__exact: "2_weeks;after;fromnow" }] },
        ],
      }).dates
    ).toEqual({ start_date: ["1_weeks;after;fromnow", "2_weeks;after;fromnow"] });
  });

  it("leaves odd shapes and unknown date directions alone", () => {
    const odd = { and: [42 as unknown, "leaf", { priority__in: ["urgent"] }] } as never;
    expect(splitDateConditions(odd)).toEqual({ expression: odd, dates: {} });
    expect(splitDateConditions({ weird__exact: "x" } as never)).toEqual({
      expression: { weird__exact: "x" },
      dates: {},
    });
    // A duplicate entry is applied once.
    expect(splitDateConditions({ start_date__exact: "1_weeks;after;fromnow,1_weeks;after;fromnow" }).dates).toEqual({
      start_date: ["1_weeks;after;fromnow"],
    });
  });

  it("keeps an exact day in JSON under the between lookup", () => {
    expect(withRichFilters({}, { start_date__range: ["1_weeks;after;fromnow", "2026-02-10"] })).toEqual({
      filters: {
        filters: '{"start_date__exact":"2026-02-10"}',
        start_date: "1_weeks;after;fromnow",
      },
    });
  });

  it("applies an empty and to the query unchanged", () => {
    const query = { perPage: 10 };
    expect(withRichFilters(query, {})).toBe(query);
    expect(withRichFilters(query, { and: [] })).toEqual({ perPage: 10 });
  });
});
