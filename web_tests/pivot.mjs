import test from "node:test";
import assert from "node:assert/strict";
import { state } from "../src/web_assets/state.js";
import { movePivotField, pivotView } from "../src/web_assets/results.js";

const layout = (rows, columns) => Object.assign(state, { pivotRows: rows, pivotColumns: columns });

test("a field dropped between chips is inserted there", () => {
  layout([1, 2, 3], []);
  movePivotField(7, "rows", 1);
  assert.deepEqual(state.pivotRows, [1, 7, 2, 3]);
  movePivotField(8, "rows");
  assert.deepEqual(state.pivotRows, [1, 7, 2, 3, 8]);
});

test("chips reorder within their area, forwards and backwards", () => {
  layout([1, 2, 3, 4], []);
  // Dropped before the chip at index 3 (4), as counted while 1 was still shown first.
  movePivotField(1, "rows", 3);
  assert.deepEqual(state.pivotRows, [2, 3, 1, 4]);
  movePivotField(4, "rows", 0);
  assert.deepEqual(state.pivotRows, [4, 2, 3, 1]);
  movePivotField(3, "rows", 4);
  assert.deepEqual(state.pivotRows, [4, 2, 1, 3]);
});

test("a chip moves between Rows and Columns at the drop position", () => {
  layout([1, 2], [5, 6]);
  movePivotField(2, "columns", 1);
  assert.deepEqual([state.pivotRows, state.pivotColumns], [[1], [5, 2, 6]]);
});

// Status × City with counts per Priority, as the server sends it.
const pivot = {
  recordCount: 10,
  headers: ["Status", "City", "P1", "P2", "Total"],
  numericColumns: [2, 3, 4],
  rows: [
    { cells: ["Closed", "Bern", "1", "0", "1"], labels: ["Closed", "Bern"], total: false, rowIndices: [0], rowFilterValues: [] },
    { cells: ["Open", "Bern", "2", "1", "3"], labels: ["Open", "Bern"], total: false, rowIndices: [1, 2, 3], rowFilterValues: [] },
    { cells: ["", "Zurich", "4", "2", "6"], labels: ["Open", "Zurich"], total: false, rowIndices: [4, 5, 6, 7, 8, 9], rowFilterValues: [] },
    { cells: ["Total", "", "7", "3", "10"], labels: [], total: true, rowIndices: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9], rowFilterValues: [] },
  ],
};
const cells = (view) => view.pivot.rows.map((row) => row.cells);

test("without filters or sorting the pivot is shown as sent", () => {
  Object.assign(state, { pivotFilters: {}, pivotSort: null });
  const view = pivotView(pivot);
  assert.deepEqual(cells(view), pivot.rows.map((row) => row.cells));
  assert.equal(view.filtered, false);
});

test("filters keep matching rows and total only what is shown", () => {
  Object.assign(state, { pivotFilters: { "label:City": { selected: ["Bern"], query: "", searchDeselected: false } }, pivotSort: null });
  const view = pivotView(pivot);
  assert.deepEqual(cells(view), [
    ["Closed", "Bern", "1", "0", "1"],
    ["Open", "Bern", "2", "1", "3"],
    ["Total", "", "3", "1", "4"],
  ]);
  assert.deepEqual(view.pivot.rows.at(-1).rowIndices, [0, 1, 2, 3]);
  assert.equal(view.pivot.rows.at(-1).filteredTotal, true);
  assert.deepEqual([view.shown, view.all], [2, 3]);
});

test("count columns filter by value too", () => {
  Object.assign(state, { pivotFilters: { "value:P1": { selected: ["4"], query: "", searchDeselected: false } }, pivotSort: null });
  assert.deepEqual(cells(pivotView(pivot))[0], ["Open", "Zurich", "4", "2", "6"]);
});

test("sorting is numeric for counts, keeps the total last and blanks only repeated labels", () => {
  Object.assign(state, { pivotFilters: {}, pivotSort: { key: "value:Total", direction: "desc" } });
  assert.deepEqual(cells(pivotView(pivot)), [
    ["Open", "Zurich", "4", "2", "6"],
    ["", "Bern", "2", "1", "3"],
    ["Closed", "Bern", "1", "0", "1"],
    ["Total", "", "7", "3", "10"],
  ]);
  state.pivotSort = { key: "label:City", direction: "asc" };
  assert.deepEqual(cells(pivotView(pivot)).map((row) => row.slice(0, 2)), [["Closed", "Bern"], ["Open", "Bern"], ["", "Zurich"], ["Total", ""]]);
});
