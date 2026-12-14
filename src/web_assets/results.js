import {editColumnTypes} from "./columns.js";
import { reviewerRows, reviewerLabel, bindReviewerFilter } from "./reviewers.js";
import { captureView, restoreView, labelMatches, clearResultsFilters } from "./view-state.js";
import { bindWorkflow, openWorkflow, renderWorkflow, renderSaveStatus, applyReviewResponse, effectiveWorkflow, selectionKey, statusLabels, stateMatches, workflowRows, displayLabel } from "./workflow.js";
import { exportClusterViewExcel, exportExcel, exportPivotExcel, fetchPivot, fetchResult, fetchRows, reanalyzeSource, restoreSession, fetchReview, saveSession } from "./api.js";
import { state } from "./state.js";
import { askDialog, hideOverlay, setStatus, showBusy, showError, showStep, statsHtml } from "./ui.js";
import { clusterId, clusterKey, escapeHtml, sameSelection } from "./utils.js";
import { activeFilterValues, compareDetailValues, detailCellValue, detailFilterLabel, detailFilterSummary, isDetailFilterActive } from "./filter-values.js";
import { createPivot, modelOver, movePivotField as movePivotLayout, pivotCellFilters as cellFilters, pivotView as pivotViewOf } from "./pivot.js";
import { openInvolvedPeople, openQuickAnalysis, closeRowDialogs } from "./row-dialogs.js";
import { newClusterDialog, restructureRefusal } from "./cluster-edit.js";
import { acceptSource } from "./source.js";
import { renderMapping } from "./mapping.js";
import { syncSettings } from "./analysis.js";

export function bindResultsEvents() {
  document.getElementById("editColumnTypes").onclick=()=>editColumnTypes(snapshot=>{applyReviewResponse(snapshot);renderResults();});
  document.getElementById("clearAllFilters").onclick=()=>{clearResultsFilters(state);renderResults();};
  document.getElementById("treeLabelFilter").oninput=e=>{state.treeLabelFilter=e.target.value;renderClusterList();};
  const top=document.getElementById("detailScrollTop"),table=document.getElementById("detailTable");
  top.onscroll=()=>{if(table.scrollLeft!==top.scrollLeft)table.scrollLeft=top.scrollLeft;};
  table.onscroll=()=>{if(top.scrollLeft!==table.scrollLeft)top.scrollLeft=table.scrollLeft;};
  const resize=new ResizeObserver(()=>syncDetailScrollbar());resize.observe(table);
  window.addEventListener("resize",syncDetailScrollbar);
  bindReviewerFilter(() => renderResults());
  bindWorkflow(() => renderResults());
  async function saving(title, action) {
    showBusy(title, "Preparing your download. Large sessions may take a while.");
    try { await action(); setStatus("Download prepared."); hideOverlay(); }
    catch (error) { showError(title, error.message); }
  }
  document.getElementById("downloadSession").addEventListener("click", () => {
    if (!state.analysis) return;
    const revision = state.review.annotations.revision;
    saving("Saving session", async () => {
      await saveSession(state.jobId, captureView(state));
      state.savedReviewRevision = revision; renderSaveStatus();
    });
  });
  document.getElementById("exportExcel").addEventListener("click", () => {
    if (state.jobId) saving("Exporting incidents", async () => { await ensureRowData(); await exportExcel(state.jobId, visibleDetailRowIndices()); });
  });

  document.getElementById("exportClusterView").addEventListener("click", async () => {
    if (!state.jobId || !state.analysis) return;
    showBusy("Exporting cluster view", "Preparing the cluster tree Excel export.");
    try {
      await ensureRowData();
      await exportClusterViewExcel(state.jobId, {
        drilldownRowIndices: treeVisibleRows() ? [...treeVisibleRows()] : null,
        workflowStates: state.workflowStates,
      });
      setStatus("Cluster view export prepared.");
      setTimeout(hideOverlay, 600);
    } catch (error) {
      setStatus(error.message, true);
      showError("Cluster view export failed", error.message);
    }
  });

  document.getElementById("quickAnalysisResults").addEventListener("click", openResultsQuickAnalysis);
  document.getElementById("createCluster").addEventListener("click", createCluster);
  document.getElementById("reanalyze").addEventListener("click", reanalyzeRecords);

  document.getElementById("clearDrilldown").addEventListener("click", () => {
    clearDetailDrilldown();
  });

  document.getElementById("pageSize").addEventListener("change", (event) => {
    state.detailPageSize = Number(event.target.value);
    state.detailPage = 1;
    renderDetailRows();
  });

  document.getElementById("previousPage").addEventListener("click", () => {
    if (state.detailPage > 1) {
      state.detailPage -= 1;
      renderDetailRows();
    }
  });

  document.getElementById("nextPage").addEventListener("click", () => {
    const totalPages = Math.max(1, Math.ceil(visibleDetailRowIndices().length / state.detailPageSize));
    if (state.detailPage < totalPages) {
      state.detailPage += 1;
      renderDetailRows();
    }
  });

  document.querySelector('[data-step="pivot"]').addEventListener("click", () => renderPivot());
  mainPivot.bind();

  document.addEventListener("click", (event) => {
    if (state.detailOpenFilterColumn == null || event.target.closest(".column-filter-menu, .column-filter-button")) return;
    state.detailOpenFilterColumn = null;
    renderDetailRows();
  });

  window.addEventListener("resize", () => applyResultsPaneWidth());
}

let loadGeneration = 0, navigationEpoch = 0;
if(typeof window!=="undefined")window.addEventListener("pane-change",()=>navigationEpoch++);
export async function loadResult(jobId) {
  const generation = ++loadGeneration, epoch = navigationEpoch;
  state.loadingAnalysis=true;
  try {
  if (jobId.startsWith("job-")) state.analysisId = null;
  const [run, metadata] = await Promise.all([fetchResult(jobId), fetchReview(jobId)]);
  if(generation !== loadGeneration || epoch !== navigationEpoch) return false;
  initializeResult(run, jobId, metadata);
  // A restored view may filter or sort: have those rows before anything reads the view.
  await ensureRowData();
  if(generation !== loadGeneration || epoch !== navigationEpoch) return false;
  renderResults(); showStep("results");
  return true;
  } finally {if(generation === loadGeneration) state.loadingAnalysis=false;}
}
export async function loadSavedSession(file) {
  const restored = await restoreSession(file);
  await loadResult(restored.jobId);
}

function initializeResult(run, jobId, metadata) {
  normalizeRunSettings(run);
  // Clusters marked for merging stay marked while the same analysis reloads, if they still exist.
  const ids = new Set(run.clusters.map((cluster) => cluster.id));
  state.mergeSelection = new Set(state.jobId === jobId ? [...(state.mergeSelection || [])].filter((id) => ids.has(id)) : []);
  state.analysis = run;
  state.rowData = emptyRowData();
  state.source = null;
  state.mapping = run.mapping || null;
  state.settings = run.settings || state.settings;
  state.jobId = jobId;
  state.selection = { type: "all" };
  state.expandedClusters = new Set();
  state.workflowStates = [];
  state.reviewerFilter = {};
  applyReviewResponse(metadata);
  state.savedReviewRevision = state.review.annotations.revision;
  state.detailPage = 1;
  state.detailColumnWidths = [];
  state.detailColumnOrder = [];
  state.detailColumnFilters = [];
  state.detailOpenFilterColumn = null;
  state.detailSort = null;
  state.detailDrilldownRowIndices = null;
  state.detailDrilldownLabel = "";
  state.pivotRows = [];
  state.pivotColumns = [];
  state.currentPivotRows = [];
  state.currentPivot = null;
  state.pivotFilters = {};
  state.pivotSort = null;
  state.pivotOpenFilter = null;
  state.selectedPivotRowIndices = null;
  state.selectedPivotRowLabel = "";
  closeRowDialogs();
  restoreView(state, metadata.view);
  document.querySelector('[data-step="mapping"]').disabled = true;
  document.querySelector('[data-step="analysis"]').disabled = true;
  document.querySelector('[data-step="results"]').disabled = false;
  document.querySelector('[data-step="pivot"]').disabled = false;
}

function normalizeRunSettings(run) {
  if (!run.settings) run.settings = {};
  if (!run.settings.label_terms) run.settings.label_terms = { boosted: [], suppressed: [], excluded: [] };
  if (!run.settings.label_terms.boosted) run.settings.label_terms.boosted = [];
  if (!run.settings.label_terms.suppressed) run.settings.label_terms.suppressed = [];
  if (!run.settings.label_terms.excluded) run.settings.label_terms.excluded = [];
}

export function renderResults(preserveEditor = false) {
  const run = state.analysis;
  applyResultsPaneWidth();
  document.getElementById("resultStats").innerHTML = statsHtml([
    ["Clusters", run.clusters.filter(c=>c.id!==0).length],
    ["Processed", run.processed_row_indices.length],
    ["Ignored", run.ignored_rows.length],
    ["Unclustered", run.unclustered_row_indices.length],
  ]);
  window.dispatchEvent(new Event("reviewer-render"));
  renderClusterList();
  renderDetailRows();
  syncCreateCluster();
  syncReanalyze();
  if (!preserveEditor) renderWorkflow(() => renderResults());
}

// "Create cluster" is greyed out, with the reason as its tooltip, when the clusters cannot change.
const CREATE_CLUSTER_TITLE = "Move the records of the details table, with its filters, to a new cluster";
function syncCreateCluster() {
  const button = document.getElementById("createCluster");
  if (!button) return;
  const refusal = restructureRefusal();
  button.disabled = Boolean(refusal);
  button.title = refusal || CREATE_CLUSTER_TITLE;
}

function syncDetailScrollbar(){
  const table=document.getElementById("detailTable"),top=document.getElementById("detailScrollTop");
  if(!table||!top)return;top.firstElementChild.style.width=`${table.scrollWidth}px`;
  top.hidden=table.scrollWidth<=table.clientWidth;top.scrollLeft=table.scrollLeft;
}
function renderClusterList() {
  if (rowDataReady()) return drawClusterList();
  const run = state.analysis;
  ensureRowData().then(ready => { if (ready && state.analysis === run) drawClusterList(); }, reportRowError);
}

function drawClusterList() {
  document.getElementById("treeLabelFilter").value=state.treeLabelFilter||"";
  const list = document.getElementById("clusterList");
  const visibleRows = treeVisibleRows();
  list.innerHTML = "";
  if (state.mergeSelection?.size) list.append(mergeNotice());
  const allRow = document.createElement("div");
  allRow.className = "tree-row all-row";
  addTreeEntry(allRow, "All incidents", visibleRows ? visibleRows.size : state.analysis.processed_row_indices.length, { type: "all" });
  list.appendChild(allRow);
  state.analysis.clusters.forEach((cluster) => {
    const clusterCount = filteredIncidentCount(cluster.incident_row_indices, visibleRows);
    if (visibleRows && clusterCount === 0) return;
    const query=state.treeLabelFilter||"";
    const parentMatches=labelMatches(displayLabel(state.review,String(cluster.id),cluster.label),query);
    const themeMatches=theme=>labelMatches(displayLabel(state.review,`${cluster.id}:${theme.id}`,theme.label),query);
    if(!parentMatches&&!cluster.subgroups.some(themeMatches))return;
    const key = clusterKey(cluster.id);
    const expanded = state.expandedClusters.has(key)||!!query;
    const row = document.createElement("div");
    row.className = "tree-row";
    if (state.mergeSelection?.has(cluster.id)) row.classList.add("merge-selected");

    const toggle = document.createElement("button");
    toggle.className = "tree-toggle";
    toggle.type = "button";
    toggle.textContent = expanded ? "v" : ">";
    toggle.setAttribute("aria-label", expanded ? "Collapse cluster" : "Expand cluster");
    toggle.setAttribute("aria-expanded", String(expanded));
    toggle.disabled = cluster.subgroups.length === 0;
    toggle.addEventListener("click", () => {
      if (expanded) {
        state.expandedClusters.delete(key);
      } else {
        state.expandedClusters.add(key);
      }
      renderClusterList();
    });

    row.appendChild(toggle);
    const clusterSelection = { type: "cluster", cluster: cluster.id };
    addTreeEntry(
      row,
      `${clusterId(cluster.id)} - ${displayLabel(state.review, String(cluster.id), cluster.label)}`,
      clusterCount,
      clusterSelection,
      "cluster-label"
    );
    row.appendChild(workflowStatus(clusterSelection));
    row.appendChild(reviewerLabel(cluster.id));
    row.appendChild(rowMenuButton(clusterSelection));
    if (state.mergeSelection?.has(cluster.id)) {
      const mark = document.createElement("span");
      mark.className = "visually-hidden";
      mark.textContent = " (selected for merge)";
      row.querySelector(".cluster-item").append(mark);
    }
    if (!stateMatches(state.review, String(cluster.id), state.workflowStates)) row.classList.add("context-parent");
    list.appendChild(row);

    if (expanded) {
      cluster.subgroups.forEach((theme) => {
        if(!parentMatches&&!themeMatches(theme))return;
        if (!stateMatches(state.review, `${cluster.id}:${theme.id}`, state.workflowStates)) return;
        const themeCount = filteredIncidentCount(theme.incident_row_indices, visibleRows);
        if (visibleRows && themeCount === 0) return;
        const themeSelection = { type: "theme", cluster: cluster.id, theme: theme.id };
        const themeRow = document.createElement("div");
        themeRow.className = "tree-row theme-row";
        addTreeEntry(
          themeRow,
          `Theme ${theme.id} - ${displayLabel(state.review, `${cluster.id}:${theme.id}`, theme.label)}`,
          themeCount,
          themeSelection,
          "theme"
        );
        themeRow.appendChild(workflowStatus(themeSelection));
        themeRow.appendChild(reviewerLabel(`${cluster.id}:${theme.id}`));
        themeRow.appendChild(rowMenuButton(themeSelection));
        list.appendChild(themeRow);
      });
    }
  });
  if (!list.querySelector(".tree-row")) {
    const message = document.createElement("p");
    message.className = "dashboard-empty";
    message.textContent = "No clusters match the current filters.";
    list.append(message);
  }
}

// Above the tree while clusters are marked: how many, and a way to unmark them all.
function mergeNotice() {
  const notice = document.createElement("div");
  notice.className = "merge-notice";
  notice.setAttribute("role", "status");
  const count = state.mergeSelection.size;
  const text = document.createElement("span");
  text.textContent = `${count} cluster${count === 1 ? "" : "s"} selected for merge: ${[...state.mergeSelection].map(clusterId).join(", ")}`;
  const clear = document.createElement("button");
  clear.type = "button";
  clear.textContent = "Clear";
  clear.title = "Unmark all clusters selected for merge";
  clear.addEventListener("click", () => {
    state.mergeSelection.clear();
    renderClusterList();
  });
  notice.append(text, clear);
  return notice;
}

export function treeVisibleRows() {
  const run = state.analysis;
  const hasColumnFilters = state.detailColumnFilters.some(isDetailFilterActive);
  const hasDrilldown = Array.isArray(state.detailDrilldownRowIndices);
  if (!run || (!hasColumnFilters && !hasDrilldown && !state.workflowStates.length && !state.reviewerFilter?.selected)) return null;

  let rowIndices = applyDetailFilters(run.processed_row_indices);
  rowIndices = applyDetailDrilldown(rowIndices);
  const reviewers = reviewerRows(state);
  if (reviewers) rowIndices = rowIndices.filter(row => reviewers.has(row));
  const workflow = workflowRows(run, state.review, state.workflowStates);
  return new Set(workflow ? rowIndices.filter(row => workflow.has(row)) : rowIndices);
}

export function filteredIncidentCount(rowIndices, visibleRows) {
  if (!visibleRows) return rowIndices.length;
  return rowIndices.reduce((count, rowIndex) => count + Number(visibleRows.has(rowIndex)), 0);
}

function addClusterButton(list, text, selection, extraClass = "") {
  const button = document.createElement("button");
  button.className = `cluster-item ${extraClass}`;

  if (sameSelection(selection, state.selection)) button.classList.add("active");
  button.textContent = text;
  button.addEventListener("click", () => {
    state.selection = selection;
    state.detailPage = 1;
    renderClusterList();
    renderDetailRows();
    renderWorkflow(() => renderResults());
  });
  list.appendChild(button);
  return button;
}

// The record count sits in its own column right of the label; clicking it selects the row too.
function addTreeEntry(row, label, count, selection, extraClass = "") {
  const button = addClusterButton(row, label, selection, extraClass);
  const counter = document.createElement("span");
  counter.className = "tree-count";
  counter.textContent = count.toLocaleString();
  counter.title = `${count.toLocaleString()} records`;
  counter.addEventListener("click", () => button.click());
  row.appendChild(counter);
  return button;
}

function workflowStatus(selection) {
  const key = selectionKey(selection), workflow = effectiveWorkflow(state.review, key);
  const status = document.createElement("span");
  status.className = "tree-status";
  status.textContent = statusLabels[workflow.status];
  status.title = `${statusLabels[workflow.status]} — ${state.review?.annotations.entries[key]?.workflow ? "independent workflow" : "inherited from cluster"}`;
  return status;
}

// ---- Row menu (⋮) ----
// One menu element serves every row; its entries depend on the row. The button carries
// data-workflow-key, so closing a popup returns focus to the row it was opened from.
// Clusters (not themes, not Unclustered) can also be marked for merging and merged.
function rowMenuItems(selection) {
  const items = [
    { action: "workflow", label: "Status and comments" },
    { action: "people", label: "Involved people" },
    { action: "quick", label: "Quick analysis" },
  ];
  if (selection.type !== "cluster" || selection.cluster === 0) return items;
  const refusal = restructureRefusal();
  const marked = state.mergeSelection?.has(selection.cluster);
  const others = [...(state.mergeSelection || [])].filter((id) => id !== selection.cluster);
  items.push(
    { separator: true },
    { action: "mergeSelect", label: marked ? "Unselect for merge" : "Select for merge", disabled: refusal },
    { action: "merge", label: "Merge with selected", disabled: refusal || (others.length ? "" : "Select other clusters first") }
  );
  return items;
}
let rowMenuSelection = null;
let rowMenuButtonOpen = null;

function rowMenuButton(selection) {
  const key = selectionKey(selection);
  const button = document.createElement("button");
  button.type = "button";
  button.className = "row-menu-button";
  button.textContent = "⋮";
  button.dataset.workflowKey = key;
  button.setAttribute("aria-haspopup", "menu");
  button.setAttribute("aria-expanded", "false");
  button.setAttribute("aria-label", `More for ${selection.type} ${key}`);
  button.title = "More actions";
  button.addEventListener("click", (event) => {
    event.stopPropagation();
    if (rowMenuButtonOpen === button) closeRowMenu();
    else openRowMenu(button, selection);
  });
  button.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      openRowMenu(button, selection);
    }
  });
  return button;
}

function rowMenu() {
  let menu = document.getElementById("rowMenu");
  if (menu) return menu;
  menu = document.createElement("div");
  menu.id = "rowMenu";
  menu.className = "row-menu hidden";
  menu.setAttribute("role", "menu");
  menu.addEventListener("click", (event) => {
    const entry = event.target.closest("[data-action]");
    if (!entry || entry.getAttribute("aria-disabled") === "true") return;
    const selection = rowMenuSelection;
    closeRowMenu();
    if (entry.dataset.action === "mergeSelect") toggleMergeSelection(selection.cluster);
    if (entry.dataset.action === "merge") mergeClusters(selection.cluster);
    if (entry.dataset.action === "workflow") openWorkflow(selection, () => renderResults());
    if (entry.dataset.action === "people") openInvolvedPeople(selection, rowDialogContext(selection));
    if (entry.dataset.action === "quick") openQuickAnalysis(selection, rowDialogContext(selection));
  });
  menu.addEventListener("keydown", (event) => {
    const entries = [...menu.querySelectorAll("[role=menuitem]")];
    const index = entries.indexOf(document.activeElement);
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      entries[(index + (event.key === "ArrowDown" ? 1 : entries.length - 1)) % entries.length].focus();
    } else if (event.key === "Escape") {
      event.preventDefault();
      closeRowMenu(true);
    } else if (event.key === "Tab") {
      closeRowMenu();
    }
  });
  document.body.append(menu);
  document.addEventListener("click", (event) => {
    if (rowMenuButtonOpen && !event.target.closest("#rowMenu")) closeRowMenu();
  });
  window.addEventListener("resize", () => closeRowMenu());
  document.addEventListener("scroll", () => closeRowMenu(), true);
  return menu;
}

function fillRowMenu(menu, selection) {
  menu.replaceChildren();
  for (const item of rowMenuItems(selection)) {
    if (item.separator) {
      const line = document.createElement("div");
      line.className = "row-menu-separator";
      line.setAttribute("role", "separator");
      menu.append(line);
      continue;
    }
    const entry = document.createElement("button");
    entry.type = "button";
    entry.dataset.action = item.action;
    entry.setAttribute("role", "menuitem");
    entry.append(item.label);
    if (item.disabled) {
      // aria-disabled keeps the entry focusable, so its reason can still be read.
      entry.setAttribute("aria-disabled", "true");
      entry.title = item.disabled;
      const hint = document.createElement("small");
      hint.textContent = item.disabled;
      entry.append(hint);
    }
    menu.append(entry);
  }
}

function openRowMenu(button, selection) {
  const menu = rowMenu();
  closeRowMenu();
  fillRowMenu(menu, selection);
  rowMenuSelection = selection;
  rowMenuButtonOpen = button;
  button.setAttribute("aria-expanded", "true");
  menu.setAttribute("aria-label", `${selection.type === "theme" ? "Theme" : "Cluster"} ${selectionKey(selection)}`);
  menu.classList.remove("hidden");
  const anchor = button.getBoundingClientRect(), bounds = menu.getBoundingClientRect();
  menu.style.left = `${Math.max(8, Math.min(anchor.right - bounds.width, window.innerWidth - bounds.width - 8))}px`;
  const below = anchor.bottom + 2;
  menu.style.top = `${below + bounds.height > window.innerHeight - 8 ? Math.max(8, anchor.top - bounds.height - 2) : below}px`;
  menu.querySelector("[role=menuitem]").focus();
}

function closeRowMenu(returnFocus = false) {
  if (!rowMenuButtonOpen) return;
  const button = rowMenuButtonOpen;
  rowMenuButtonOpen = null;
  rowMenuSelection = null;
  button.setAttribute("aria-expanded", "false");
  document.getElementById("rowMenu")?.classList.add("hidden");
  if (returnFocus && button.isConnected) button.focus();
}

// ---- Row data held by the server ----
// The browser knows which rows belong to which cluster and theme, but not what they say.
// It asks the server for the rows matching the column filters, the sort rank of each row,
// the text of the visible page and the values offered by the open filter menu, and keeps
// the answers here until the view changes. Everything that reads the view stays synchronous.
function emptyRowData() {
  return { filterKey: "[]", match: null, sortColumn: null, ranks: null, page: new Map(), valuesKey: null, values: [] };
}

function rowData() {
  return (state.rowData ||= emptyRowData());
}

function activeFilters(except = null) {
  return (state.detailColumnFilters || []).flatMap((filter, column) =>
    Array.isArray(filter?.selected) && column !== except
      ? [{
          column,
          selected: filter.selected.map(detailCellValue),
          mode: state.dateFilterModes?.[column] || "exact",
          columnType: state.analysis?.column_types?.[column] || null,
        }]
      : []
  );
}

// Identifies the column filters the matching rows were asked for.
export function detailFilterKey() {
  return JSON.stringify(activeFilters());
}

function sortColumn() {
  const sort = state.detailSort;
  return sort && sort.direction !== "none" ? sort.column : null;
}

function rowDataReady() {
  const data = rowData(), column = sortColumn();
  return data.filterKey === detailFilterKey() && (column == null || data.sortColumn === column);
}

let rowLoad = null;
// Resolves once the matching rows and sort ranks fit the current view; false if another
// analysis was opened meanwhile.
export function ensureRowData() {
  if (!state.analysis || rowDataReady()) return Promise.resolve(!!state.analysis);
  return (rowLoad ||= loadRowData().finally(() => { rowLoad = null; }));
}

async function loadRowData() {
  for (;;) {
    const run = state.analysis, jobId = state.jobId, data = rowData(), key = detailFilterKey(), column = sortColumn();
    if (data.filterKey !== key) {
      const filters = activeFilters();
      const match = filters.length ? new Set((await fetchRows(jobId, { query: "match", filters })).rowIndices) : null;
      if (state.analysis !== run) return false;
      data.match = match;
      data.filterKey = key;
    } else if (column != null && data.sortColumn !== column) {
      const { ranks } = await fetchRows(jobId, { query: "order", column });
      if (state.analysis !== run) return false;
      const byRow = [];
      run.processed_row_indices.forEach((row, position) => { byRow[row] = ranks[position]; });
      data.ranks = byRow;
      data.sortColumn = column;
    } else {
      return true;
    }
    // The view may have changed while the server answered: check again.
  }
}

function detailPage() {
  const rowIndices = visibleDetailRowIndices();
  const totalRows = rowIndices.length;
  const pageSize = state.detailPageSize;
  const totalPages = Math.max(1, Math.ceil(totalRows / pageSize));
  state.detailPage = Math.min(Math.max(1, state.detailPage), totalPages);
  const start = (state.detailPage - 1) * pageSize;
  return { totalRows, totalPages, start, pageRows: rowIndices.slice(start, start + pageSize) };
}

// The values of the open filter menu's column: among the selected cluster or theme, for
// rows passing the other columns' filters.
function valuesQuery() {
  const column = state.detailOpenFilterColumn;
  if (column == null || !state.analysis) return null;
  const query = {
    query: "values",
    column,
    mode: state.dateFilterModes?.[column] || "exact",
    columnType: state.analysis.column_types?.[column] || null,
    filters: activeFilters(column),
  };
  if (state.selection?.type === "cluster" || state.selection?.type === "theme") query.cluster = state.selection.cluster;
  if (state.selection?.type === "theme") query.theme = state.selection.theme;
  return query;
}

function detailDataReady() {
  if (!rowDataReady()) return false;
  const data = rowData(), query = valuesQuery();
  return detailPage().pageRows.every((row) => data.page.has(row)) && (!query || data.valuesKey === JSON.stringify(query));
}

async function loadDetailData() {
  const run = state.analysis, jobId = state.jobId;
  if (!(await ensureRowData())) return false;
  const data = rowData(), { pageRows } = detailPage();
  const missing = pageRows.filter((row) => !data.page.has(row));
  const query = valuesQuery(), valuesKey = query && JSON.stringify(query);
  const [page, values] = await Promise.all([
    missing.length ? fetchRows(jobId, { query: "page", rowIndices: missing }) : null,
    query && data.valuesKey !== valuesKey ? fetchRows(jobId, query) : null,
  ]);
  if (state.analysis !== run) return false;
  if (page) {
    // Only the visible page is kept.
    const kept = new Map(pageRows.filter((row) => data.page.has(row)).map((row) => [row, data.page.get(row)]));
    missing.forEach((row, position) => { if (page.rows[position]) kept.set(row, page.rows[position]); });
    data.page = kept;
  }
  if (values) {
    data.values = values.values;
    data.valuesKey = valuesKey;
  }
  return true;
}

function reportRowError(error) {
  setStatus(`Could not load records: ${error.message}`, true);
}

let detailRender = 0;
function renderDetailRows(focusFilterColumn = null, focusTarget = "search") {
  const run = state.analysis;
  syncDetailColumnState(run.source.headers.length);
  const render = ++detailRender;
  if (detailDataReady()) return drawDetailRows(focusFilterColumn, focusTarget);
  // A later render supersedes this one; its own data is already on the way.
  loadDetailData().then(
    (ready) => { if (ready && render === detailRender && state.analysis === run) drawDetailRows(focusFilterColumn, focusTarget); },
    (error) => { if (render === detailRender) reportRowError(error); }
  );
}

function drawDetailRows(focusFilterColumn, focusTarget) {
  const run = state.analysis;
  const { totalRows, totalPages, start, pageRows } = detailPage();
  const page = rowData().page;
  const rows = pageRows.map((index) => page.get(index)).filter(Boolean);
  renderResultsTable("detailTable", run.source.headers, rows);
  requestAnimationFrame(syncDetailScrollbar);
  if (focusFilterColumn != null) restoreFilterFocus(focusFilterColumn, focusTarget);
  renderPagination(totalRows, start, rows.length, totalPages);
  renderDrilldownState();
  renderPivot();
}

function detailRowIndices() {
  return selectionRowIndices(state.selection);
}

// Every record of a cluster or theme (all processed records otherwise), whatever the filters.
function selectionRowIndices(selection) {
  const run = state.analysis;
  if (!run) return [];
  if (selection?.type !== "cluster" && selection?.type !== "theme") return run.processed_row_indices;
  const cluster = run.clusters.find((item) => item.id === selection.cluster);
  if (selection.type === "cluster") return cluster?.incident_row_indices || [];
  return cluster?.subgroups.find((item) => item.id === selection.theme)?.incident_row_indices || [];
}

// What the ⋮ menu's popups need: the records of the row, and a way to show some of them in Results.
function rowDialogContext(selection) {
  return {
    jobId: state.jobId,
    headers: state.analysis.source.headers,
    rowIndices: selectionRowIndices(selection),
    label: rowLabel(selection),
    // A count clicked in Quick analysis shows exactly its records: every Results filter is
    // cleared first (as "Clear all Filters" does), then the row and the count are selected.
    show: ({ rowIndices, label, filters = [] }) => {
      clearResultsFilters(state);
      state.selection = selection;
      setDrilldown(rowIndices, label);
      applyColumnFilters(filters);
      renderResults();
      showStep("results");
    },
  };
}

// ---- Merging and creating clusters (see cluster-edit.js and src/restructure.rs) ----
function toggleMergeSelection(cluster) {
  if (state.mergeSelection.has(cluster)) state.mergeSelection.delete(cluster);
  else state.mergeSelection.add(cluster);
  renderClusterList();
}

async function mergeClusters(target) {
  const others = [...state.mergeSelection].filter((id) => id !== target);
  const clusters = [target, ...others].map((id) => state.analysis.clusters.find((cluster) => cluster.id === id)).filter(Boolean);
  const records = clusters.reduce((sum, cluster) => sum + cluster.incident_row_indices.length, 0);
  const themes = clusters.reduce((sum, cluster) => sum + cluster.subgroups.length, 0);
  const result = await newClusterDialog({
    title: "Merge clusters",
    message:
      `${others.map(clusterId).join(", ")} and ${clusterId(target)} become one new cluster with ` +
      `${records.toLocaleString()} records and ${themes} themes. The themes keep their status, reviewer and comments; ` +
      `the merged clusters' own comments move to the new cluster, and the merged clusters are removed.`,
    change: { kind: "merge", target, others },
  });
  if (!result) return;
  state.mergeSelection.clear();
  await reloadAfterRestructure(result.cluster);
}

async function createCluster() {
  if (!state.analysis || restructureRefusal()) return;
  const button = document.getElementById("createCluster");
  button.disabled = true;
  try {
    await ensureRowData();
  } catch (error) {
    reportRowError(error);
    return;
  } finally {
    syncCreateCluster();
  }
  const rows = visibleDetailRowIndices();
  if (!rows.length) {
    setStatus("No records are shown to put in a new cluster.", true);
    return;
  }
  const result = await newClusterDialog({
    title: "Create cluster",
    message:
      `The ${rows.length.toLocaleString()} records shown in the details table (all pages, with the current filters) move to a new cluster, ` +
      `whose themes are detected like the analysis does. Themes and clusters left without records are removed.`,
    change: { kind: "create", rows },
  });
  if (result) await reloadAfterRestructure(result.cluster);
}

// "Re-analyze": the records of the details table (all pages, with its filters) become the
// source of a new analysis with this analysis's mapping and settings. The browser moves to
// the Analysis step, where the settings can be changed before starting. The job is kept one
// day unless its result is saved centrally.
async function reanalyzeRecords() {
  if (!state.analysis || state.role === "Read Only User") return;
  const button = document.getElementById("reanalyze");
  button.disabled = true;
  try {
    await ensureRowData();
  } catch (error) {
    reportRowError(error);
    return;
  } finally {
    syncReanalyze();
  }
  const rows = visibleDetailRowIndices();
  if (!rows.length) {
    setStatus("No records are shown to re-analyze.", true);
    return;
  }
  const unsaved = state.analysisId ? "" : " The current result is not saved centrally; it stays available under your jobs for its retention period.";
  const confirmed = await askDialog(
    "Re-analyze records",
    `The ${rows.length.toLocaleString()} records shown in the details table (all pages, with the current filters) become the source of a new analysis, ` +
      `with the same field mapping and settings, which you can change before starting it. ` +
      `The new job and its data are kept for 1 day; save the result centrally to keep it like any other analysis.${unsaved}`,
    { confirmLabel: "Re-analyze" },
  );
  if (!confirmed) return;
  let source;
  try {
    source = await reanalyzeSource(rows);
  } catch (error) {
    setStatus(error.message, true);
    showError("Re-analysis failed", error.message);
    return;
  }
  closeRowDialogs();
  Object.assign(state, {
    analysisId: null, shared: null, selection: null,
    detailDrilldownRowIndices: null, detailDrilldownLabel: "",
    selectedPivotRowIndices: null, selectedPivotRowLabel: "",
  });
  state.mergeSelection?.clear();
  acceptSource(source);
  state.mapping = source.mapping;
  state.settings = source.settings;
  renderMapping();
  syncSettings();
  showStep("analysis");
  setStatus(`Ready to re-analyze ${source.rowCount.toLocaleString()} records with the same mapping and settings. Change the settings if needed, then choose Start Analysis. The job is kept for ${source.retentionDays} day unless saved centrally.`);
}
function syncReanalyze() {
  const button = document.getElementById("reanalyze");
  if (!button) return;
  const readOnly = state.role === "Read Only User";
  button.disabled = readOnly;
  button.title = readOnly ? "Read-only users cannot start analyses" : "Start a new analysis of the records of the details table, with its filters";
}

// After the clusters changed: the analysis is read again, with the view kept but filters
// cleared, and the new cluster selected (`cluster`, when this person made the change).
export async function reloadAfterRestructure(cluster = null) {
  const view = captureView(state);
  const loaded = await loadResult(state.jobId);
  if (loaded === false) return;
  restoreView(state, view);
  const ids = new Set(state.analysis.clusters.map((item) => String(item.id)));
  state.expandedClusters = new Set([...state.expandedClusters].filter((id) => ids.has(id)));
  if (cluster != null) {
    clearResultsFilters(state);
    state.selection = { type: "cluster", cluster: Number(cluster) };
    state.expandedClusters.add(String(cluster));
  } else if (state.selection?.cluster != null && !ids.has(String(state.selection.cluster))) {
    state.selection = { type: "all" };
  } else if (state.selection?.type === "theme") {
    const owner = state.analysis.clusters.find((item) => item.id === state.selection.cluster);
    if (!owner?.subgroups.some((theme) => theme.id === state.selection.theme)) state.selection = { type: "cluster", cluster: owner.id };
  }
  state.detailPage = 1;
  renderResults();
  if (cluster != null) document.querySelector(`[data-workflow-key="${CSS.escape(String(cluster))}"]`)?.closest(".tree-row")?.scrollIntoView({ block: "nearest" });
}

// Quick analysis from the Results pane: the records of the details table, all pages, with
// every filter applied. A count clicked there clears the filters and shows exactly its records.
async function openResultsQuickAnalysis() {
  if (!state.analysis) return;
  const button = document.getElementById("quickAnalysisResults");
  button.disabled = true;
  try {
    await ensureRowData();
  } catch (error) {
    reportRowError(error);
    return;
  } finally {
    button.disabled = false;
  }
  const selection = state.selection?.type === "cluster" || state.selection?.type === "theme" ? state.selection : { type: "all" };
  const rowIndices = visibleDetailRowIndices();
  const scope = selection.type === "all" ? "All incidents" : rowLabel(selection);
  const filtered = rowIndices.length !== selectionRowIndices(selection).length;
  openQuickAnalysis(selection, {
    ...rowDialogContext(selection),
    rowIndices,
    label: `Details table: ${scope}${filtered ? " (filtered)" : ""}`,
    returnFocus: () => button,
  });
}

function rowLabel(selection) {
  if (selection?.type !== "cluster" && selection?.type !== "theme") return "All incidents";
  const cluster = state.analysis.clusters.find((item) => item.id === selection.cluster);
  const theme = selection.type === "theme" ? cluster?.subgroups.find((item) => item.id === selection.theme) : null;
  if (!cluster) return selectionKey(selection);
  const clusterText = `${clusterId(cluster.id)} - ${displayLabel(state.review, String(cluster.id), cluster.label)}`;
  if (!theme) return clusterText;
  return `${clusterId(cluster.id)} / Theme ${theme.id} - ${displayLabel(state.review, selectionKey(selection), theme.label)}`;
}

function visibleDetailRowIndices() {
  const run = state.analysis;
  if (!run) return [];
  let rowIndices = detailRowIndices();
  rowIndices = applyDetailFilters(rowIndices);
  rowIndices = applyDetailDrilldown(rowIndices);
  const reviewers = reviewerRows(state);
  if (reviewers) rowIndices = rowIndices.filter(row => reviewers.has(row));
  const workflow = workflowRows(run, state.review, state.workflowStates);
  if (workflow) rowIndices = rowIndices.filter(row => workflow.has(row));
  return applyDetailSort(rowIndices);
}

// Until the server has answered for the current filters, no row counts as matching: showing
// or exporting nothing is safer than showing or exporting rows the filters exclude.
function applyDetailFilters(rowIndices) {
  if (!activeFilters().length) return rowIndices;
  const data = rowData();
  if (data.filterKey !== detailFilterKey() || !data.match) return [];
  return rowIndices.filter((rowIndex) => data.match.has(rowIndex));
}

function applyDetailDrilldown(rowIndices) {
  if (!Array.isArray(state.detailDrilldownRowIndices)) return rowIndices;
  const drilldownRows = new Set(state.detailDrilldownRowIndices);
  return rowIndices.filter((rowIndex) => drilldownRows.has(rowIndex));
}

// Rows with equal values share a rank and keep their source order in either direction.
function applyDetailSort(rowIndices) {
  const column = sortColumn(), data = rowData();
  if (column == null || data.sortColumn !== column) return rowIndices;
  const direction = state.detailSort.direction === "desc" ? -1 : 1, ranks = data.ranks;
  return [...rowIndices].sort(
    (leftIndex, rightIndex) => ((ranks[leftIndex] ?? 0) - (ranks[rightIndex] ?? 0)) * direction || leftIndex - rightIndex
  );
}


function renderPagination(totalRows, start, shownRows, totalPages) {
  const first = totalRows === 0 ? 0 : start + 1;
  const last = start + shownRows;
  document.getElementById("pageStatus").textContent =
    `${first}-${last} of ${totalRows} records, page ${state.detailPage} of ${totalPages}`;
  document.getElementById("previousPage").disabled = state.detailPage <= 1;
  document.getElementById("nextPage").disabled = state.detailPage >= totalPages;
}

function renderDrilldownState() {
  const button = document.getElementById("clearDrilldown");
  const active = Array.isArray(state.detailDrilldownRowIndices);
  button.classList.toggle("hidden", !active);
  if (active) {
    button.textContent = `Clear Detail Filter (${state.detailDrilldownRowIndices.length})`;
    button.title = state.detailDrilldownLabel ? `Clear ${state.detailDrilldownLabel}` : "Clear detail filter";
  } else {
    button.textContent = "Clear Detail Filter";
    button.removeAttribute("title");
  }
}

function renderResultsTable(targetId, headers, rows) {
  const target = document.getElementById(targetId);
  if (!headers.length) {
    target.innerHTML = "";
    return;
  }
  const incidentNumberColumn = state.analysis?.mapping?.incident_number;
  const columnOrder = detailColumnOrder(headers.length);
  const colgroup = `<colgroup>${columnOrder
    .map((column) => {
      const width = state.detailColumnWidths[column];
      return `<col${width ? ` style="width:${width}px"` : ""}>`;
    })
    .join("")}</colgroup>`;
  target.innerHTML = `<table>${colgroup}<thead><tr>${columnOrder
    .map((column, position) => {
      const dragAttrs = ` draggable="true" data-column="${column}" data-position="${position}"`;
      const handle = `<span class="column-resizer" data-column="${column}" data-position="${position}"></span>`;
      const filter = state.detailColumnFilters[column];
      const filterSummary = detailFilterSummary(filter);
      const filterActive = isDetailFilterActive(filter) ? " active" : "";
      const filterOpen = state.detailOpenFilterColumn === column;
      const sortLabel = detailSortLabel(column);
      const sortActive = state.detailSort?.column === column && state.detailSort.direction !== "none" ? " active" : "";
      return `<th class="${filterOpen ? "filter-open" : ""}"${dragAttrs}>
        <div class="column-head">
          <span class="column-title" title="${escapeHtml(headers[column])}">${escapeHtml(headers[column])}</span>
          <button class="column-sort${sortActive}" type="button" data-column="${column}" title="Sort by ${escapeHtml(
        headers[column]
      )}">${sortLabel}</button>
          <button class="column-filter-button${filterActive}" type="button" data-column="${column}" title="Filter ${escapeHtml(
        headers[column]
      )}" aria-haspopup="true" aria-expanded="${filterOpen ? "true" : "false"}">${escapeHtml(filterSummary)}</button>
        </div>
        ${filterOpen ? renderDetailFilterMenu(column, headers[column]) : ""}
        ${handle}
      </th>`;
    })
    .join("")}</tr></thead><tbody>${rows
    .map(
      (row) =>
        `<tr>${columnOrder
          .map((column) => renderDetailCell(row, column, incidentNumberColumn))
          .join("")}</tr>`
    )
    .join("")}</tbody></table>`;
  bindColumnControls(target);
  bindColumnResizers(target);
  bindColumnDrag(target);
}

function renderDetailCell(row, column, incidentNumberColumn) {
  const value = row[column] || "";
  const text = escapeHtml(value);
  if (column !== incidentNumberColumn || !value) {
    return `<td title="${text}">${text}</td>`;
  }
  const href = `https://goto/snow-id/${encodeURIComponent(value)}`;
  return `<td title="${text}"><a href="${escapeHtml(href)}" target="_blank" rel="noopener noreferrer">${text}</a></td>`;
}

// ---- Pivot pane ----
// The pivot summarizes the records shown in Results; its layout and view live in `state`,
// so they are saved with the session. See pivot.js.
const mainPivot = createPivot(
  () => document.getElementById("pivot"),
  modelOver(state, {
    rows: "pivotRows", columns: "pivotColumns", filters: "pivotFilters", sort: "pivotSort",
    openFilter: "pivotOpenFilter", current: "currentPivot", currentRows: "currentPivotRows",
    requestId: "pivotRequestId", selectedRowIndices: "selectedPivotRowIndices", selectedLabel: "selectedPivotRowLabel",
  }),
  {
    headers: () => state.analysis?.source.headers ?? null,
    jobId: () => state.jobId,
    rowIndices: () => visibleDetailRowIndices(),
    fetch: fetchPivot,
    sizeFields: true,
    showCell: ({ row, filters }) => {
      // The total of a filtered pivot counts only the rows shown, which no column filter can express.
      if (row?.filteredTotal) setDrilldown([...row.rowIndices], "filtered pivot total");
      applyColumnFilters(filters);
      showDetailResults();
    },
    showRows: ({ rowIndices, label }) => {
      setDrilldown(rowIndices, label);
      showDetailResults();
    },
    export: exportMainPivot,
  }
);

function renderPivot() {
  mainPivot.render();
}

async function exportMainPivot() {
  if (!state.jobId || !state.analysis) return;
  if (!state.pivotRows.length && !state.pivotColumns.length) {
    showError("Pivot export failed", "Add at least one field to Rows or Columns before exporting.");
    return;
  }
  showBusy("Exporting pivot", "Preparing the pivot Excel export.");
  try {
    await ensureRowData();
    await exportPivotExcel(state.jobId, visibleDetailRowIndices(), state.pivotRows, state.pivotColumns);
    setStatus("Pivot export prepared.");
    setTimeout(hideOverlay, 600);
  } catch (error) {
    setStatus(error.message, true);
    showError("Pivot export failed", error.message);
  }
}

// Kept for the unit tests: the Pivot pane's layout and view.
export function movePivotField(column, area, index) {
  mainPivot.move(column, area, index);
}

export function pivotView(pivot) {
  return pivotViewOf({ filters: state.pivotFilters, sort: state.pivotSort }, pivot);
}

export function pivotCellFilters(pivot, rowIndex, tableColumn, rowColumns = state.pivotRows, columnColumns = state.pivotColumns) {
  return cellFilters(pivot, rowIndex, tableColumn, rowColumns, columnColumns);
}

function setDrilldown(rowIndices, label) {
  state.detailDrilldownRowIndices = rowIndices;
  state.detailDrilldownLabel = label;
}

// Each filter selects exact values of one column, replacing that column's Results filter.
function applyColumnFilters(filters) {
  syncDetailColumnState(state.analysis.source.headers.length);
  filters.forEach(({ column, selected }) => {
    (state.dateFilterModes ||= [])[column] = "exact";
    state.detailColumnFilters[column] = {
      selected: selected.map(detailCellValue).sort(compareDetailValues),
      query: "",
      searchDeselected: false,
    };
  });
}

function showDetailResults() {
  state.detailOpenFilterColumn = null;
  state.detailPage = 1;
  renderClusterList();
  renderDetailRows();
  showStep("results");
}

function clearDetailDrilldown() {
  state.detailDrilldownRowIndices = null;
  state.detailDrilldownLabel = "";
  state.detailPage = 1;
  renderClusterList();
  renderDetailRows();
}

function detailColumnOrder(columnCount) {
  if (state.detailColumnOrder.length !== columnCount) {
    state.detailColumnOrder = Array.from({ length: columnCount }, (_, index) => index);
  }
  return state.detailColumnOrder;
}

function syncDetailColumnState(columnCount) {
  detailColumnOrder(columnCount);
  state.detailColumnFilters = Array.from({ length: columnCount }, (_, index) =>
    normalizeDetailFilter(state.detailColumnFilters[index])
  );
  if (state.detailOpenFilterColumn != null && state.detailOpenFilterColumn >= columnCount) state.detailOpenFilterColumn = null;
  if (state.detailSort && state.detailSort.column >= columnCount) state.detailSort = null;
}

function normalizeDetailFilter(filter) {
  if (filter && typeof filter === "object") {
    return {
      selected: Array.isArray(filter.selected) ? [...new Set(filter.selected.map(detailCellValue))] : null,
      query: String(filter.query || ""),
      searchDeselected: Boolean(filter.searchDeselected),
    };
  }
  const query = String(filter || "");
  return { selected: null, query, searchDeselected: false };
}





function renderDetailFilterMenu(column, header) {
  const filter = state.detailColumnFilters[column];
  const query = String(filter.query || "");
  const queryText = query.trim().toLocaleLowerCase();
  const values = detailFilterValues(column);
  const visibleValues = queryText
    ? values.filter((value) => detailFilterLabel(value).toLocaleLowerCase().includes(queryText))
    : values;
  const selectedValues = activeFilterValues(filter);
  const allVisibleSelected =
    visibleValues.length > 0 && visibleValues.every((value) => !selectedValues || selectedValues.has(value));

  return `<div class="column-filter-menu" data-column="${column}" role="dialog" aria-label="Filter ${escapeHtml(header)}">
    ${state.analysis.column_types?.[column]?.dataType==="Date/Time"?`<label>Filter date/time by <select class="date-filter-mode" data-column="${column}" aria-label="Date filter mode">${[["exact","Exact value"],["date","Date only"],["month","Month only (year-month)"]].map(([value,label])=>`<option value="${value}" ${(state.dateFilterModes?.[column]||"exact")===value?"selected":""}>${label}</option>`).join("")}</select></label>`:""}
    <input class="column-filter-search" data-column="${column}" type="search" value="${escapeHtml(
    query
  )}" placeholder="Search values" aria-label="Search ${escapeHtml(header)} values" />
    <div class="column-filter-actions">
      <button class="filter-clear" type="button" data-column="${column}" ${
    isDetailFilterActive(filter) ? "" : "disabled"
  }>Clear</button>
    </div>
    <div class="column-filter-options">
      <label class="column-filter-option column-filter-select-all" title="${
        allVisibleSelected ? "Deselect all visible values" : "Select all visible values"
      }">
        <input class="filter-select-visible" type="checkbox" data-column="${column}" ${
    visibleValues.length ? "" : "disabled"
  } ${allVisibleSelected ? "checked" : ""} />
        <span>Select All</span>
      </label>
      ${
        visibleValues.length
          ? visibleValues
              .map((value) => {
                const checked = !selectedValues || selectedValues.has(value);
                return `<label class="column-filter-option" title="${escapeHtml(detailFilterLabel(value))}">
                  <input type="checkbox" data-column="${column}" value="${escapeHtml(value)}" ${checked ? "checked" : ""} />
                  <span>${escapeHtml(detailFilterLabel(value))}</span>
                </label>`;
              })
              .join("")
          : `<div class="column-filter-empty">No matching values</div>`
      }
    </div>
  </div>`;
}


// Values of the open filter menu's column, sorted by the server.
function detailFilterValues(column) {
  const query = valuesQuery(), data = rowData();
  return query && query.column === column && data.valuesKey === JSON.stringify(query) ? data.values : [];
}

function detailSortLabel(column) {
  if (state.detailSort?.column !== column) return "▴▾";
  if (state.detailSort.direction === "asc") return "▴";
  if (state.detailSort.direction === "desc") return "▾";
  return "▴▾";
}

export function bindResultsSplitter() {
  const splitter = document.getElementById("resultsSplitter");
  const layout = document.querySelector(".results-layout");
  if (!splitter || !layout) return;

  splitter.addEventListener("mousedown", (event) => {
    event.preventDefault();
    const startX = event.clientX;
    const startWidth = document.getElementById("clusterList").getBoundingClientRect().width;
    document.body.classList.add("is-resizing");

    const onMove = (moveEvent) => {
      const bounds = layout.getBoundingClientRect();
      const minWidth = 280;
      const maxWidth = Math.max(minWidth, bounds.width - 420);
      state.resultsTreeWidth = Math.min(maxWidth, Math.max(minWidth, startWidth + moveEvent.clientX - startX));
      applyResultsPaneWidth();
    };

    const onUp = () => {
      document.body.classList.remove("is-resizing");
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    };

    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  });
}

function applyResultsPaneWidth() {
  const layout = document.querySelector(".results-layout");
  if (!layout || !state.resultsTreeWidth) return;
  const bounds = layout.getBoundingClientRect();
  const minWidth = 280;
  const maxWidth = Math.max(minWidth, bounds.width - 420);
  state.resultsTreeWidth = Math.min(maxWidth, Math.max(minWidth, state.resultsTreeWidth));
  layout.style.gridTemplateColumns = `${state.resultsTreeWidth}px 8px minmax(0, 1fr)`;
}

function bindColumnResizers(target) {
  target.querySelectorAll(".column-resizer").forEach((handle) => {
    handle.addEventListener("mousedown", (event) => {
      event.preventDefault();
      event.stopPropagation();
      const column = Number(handle.dataset.column);
      const position = Number(handle.dataset.position);
      const table = target.querySelector("table");
      const col = table?.querySelectorAll("col")[position];
      const th = handle.closest("th");
      const startX = event.clientX;
      const startWidth = state.detailColumnWidths[column] || th.getBoundingClientRect().width;
      document.body.classList.add("is-resizing");

      const onMove = (moveEvent) => {
        const width = Math.max(80, startWidth + moveEvent.clientX - startX);
        state.detailColumnWidths[column] = width;
        if (col) col.style.width = `${width}px`;
        requestAnimationFrame(syncDetailScrollbar);
      };

      const onUp = () => {
        document.body.classList.remove("is-resizing");
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
      };

      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    });
  });
}

function bindColumnControls(target) {
  target.querySelectorAll(".date-filter-mode").forEach(select=>select.onchange=()=>{const column=Number(select.dataset.column);(state.dateFilterModes||=[])[column]=select.value;state.detailColumnFilters[column]={selected:null,query:"",searchDeselected:false};state.detailPage=1;renderClusterList();renderDetailRows(column);});
  target.querySelectorAll(".column-sort").forEach((button) => {
    button.addEventListener("mousedown", (event) => event.stopPropagation());
    button.addEventListener("click", (event) => {
      event.stopPropagation();
      const column = Number(button.dataset.column);
      state.detailSort = nextDetailSort(column);
      state.detailPage = 1;
      renderDetailRows();
    });
  });

  target.querySelectorAll(".column-filter-button").forEach((button) => {
    button.addEventListener("mousedown", (event) => event.stopPropagation());
    button.addEventListener("click", (event) => {
      event.stopPropagation();
      const column = Number(button.dataset.column);
      state.detailOpenFilterColumn = state.detailOpenFilterColumn === column ? null : column;
      renderDetailRows(column);
    });
  });

  target.querySelectorAll(".column-filter-menu").forEach((menu) => {
    menu.addEventListener("mousedown", (event) => event.stopPropagation());
    menu.addEventListener("click", (event) => event.stopPropagation());
  });

  target.querySelectorAll(".column-filter-search").forEach((input) => {
    input.addEventListener("mousedown", (event) => event.stopPropagation());
    input.addEventListener("click", (event) => event.stopPropagation());
    input.addEventListener("input", () => {
      const column = Number(input.dataset.column);
      updateDetailFilterQuery(column, input.value);
      state.detailOpenFilterColumn = column;
      renderClusterList();
      renderDetailRows(column, "search");
    });
  });

  target.querySelectorAll(".column-filter-option input:not(.filter-select-visible)").forEach((checkbox) => {
    checkbox.addEventListener("change", () => {
      const column = Number(checkbox.dataset.column);
      setDetailFilterValue(column, checkbox.value, checkbox.checked);
      renderClusterList();
      renderDetailRows(column);
    });
  });

  target.querySelectorAll(".filter-select-visible").forEach((checkbox) => {
    checkbox.addEventListener("change", () => {
      const column = Number(checkbox.dataset.column);
      toggleVisibleFilterValues(column);
      renderClusterList();
      renderDetailRows(column);
    });
  });

  target.querySelectorAll(".filter-clear").forEach((button) => {
    button.addEventListener("click", () => {
      const column = Number(button.dataset.column);
      state.detailColumnFilters[column] = { selected: null, query: "", searchDeselected: false };
      state.detailPage = 1;
      state.detailOpenFilterColumn = column;
      renderClusterList();
      renderDetailRows(column);
    });
  });
}

function updateDetailFilterQuery(column, query) {
  const filter = state.detailColumnFilters[column];
  const previousQuery = String(filter.query || "");
  const nextQuery = String(query || "");
  if (nextQuery && !previousQuery && !filter.searchDeselected) {
    filter.selected = [];
    filter.searchDeselected = true;
    state.detailPage = 1;
  }
  if (!nextQuery) {
    filter.searchDeselected = false;
  }
  filter.query = nextQuery;
}

function setDetailFilterValue(column, value, checked) {
  const filter = state.detailColumnFilters[column];
  const values = activeFilterValues(filter) || new Set(detailFilterValues(column));
  if (checked) {
    values.add(value);
  } else {
    values.delete(value);
  }
  filter.selected = [...values].sort(compareDetailValues);
  state.detailPage = 1;
  state.detailOpenFilterColumn = column;
}

function toggleVisibleFilterValues(column) {
  const filter = state.detailColumnFilters[column];
  const queryText = String(filter.query || "").trim().toLocaleLowerCase();
  const visibleValues = detailFilterValues(column).filter((value) =>
    queryText ? detailFilterLabel(value).toLocaleLowerCase().includes(queryText) : true
  );
  const selectedValues = activeFilterValues(filter) || new Set(detailFilterValues(column));
  const allVisibleSelected = visibleValues.length > 0 && visibleValues.every((value) => selectedValues.has(value));
  visibleValues.forEach((value) => {
    if (allVisibleSelected) {
      selectedValues.delete(value);
    } else {
      selectedValues.add(value);
    }
  });
  filter.selected = [...selectedValues].sort(compareDetailValues);
  state.detailPage = 1;
  state.detailOpenFilterColumn = column;
}

function nextDetailSort(column) {
  if (state.detailSort?.column !== column) return { column, direction: "asc" };
  if (state.detailSort.direction === "asc") return { column, direction: "desc" };
  return null;
}

function restoreFilterFocus(column, focusTarget = "search") {
  if (focusTarget === "button") {
    document.querySelector(`.column-filter-button[data-column="${column}"]`)?.focus();
    return;
  }
  const input = document.querySelector(`.column-filter-search[data-column="${column}"]`);
  if (input) {
    input.focus();
    const length = input.value.length;
    input.setSelectionRange(length, length);
    return;
  }
  document.querySelector(`.column-filter-button[data-column="${column}"]`)?.focus();
}

function bindColumnDrag(target) {
  target.querySelectorAll("th[draggable='true']").forEach((header) => {
    header.addEventListener("dragstart", (event) => {
      if (event.target.closest(".column-filter-menu, .column-filter-button, .column-sort, .column-resizer")) {
        event.preventDefault();
        return;
      }
      event.dataTransfer.effectAllowed = "move";
      event.dataTransfer.setData("text/plain", header.dataset.column);
      header.classList.add("dragging");
    });

    header.addEventListener("dragend", () => {
      target.querySelectorAll("th").forEach((item) => item.classList.remove("dragging", "drag-over"));
    });

    header.addEventListener("dragover", (event) => {
      event.preventDefault();
      event.dataTransfer.dropEffect = "move";
      header.classList.add("drag-over");
    });

    header.addEventListener("dragleave", () => {
      header.classList.remove("drag-over");
    });

    header.addEventListener("drop", (event) => {
      event.preventDefault();
      const sourceColumn = Number(event.dataTransfer.getData("text/plain"));
      const targetColumn = Number(header.dataset.column);
      moveDetailColumn(sourceColumn, targetColumn);
      renderDetailRows();
    });
  });
}

function moveDetailColumn(sourceColumn, targetColumn) {
  if (sourceColumn === targetColumn) return;
  const order = [...state.detailColumnOrder];
  const sourceIndex = order.indexOf(sourceColumn);
  const targetIndex = order.indexOf(targetColumn);
  if (sourceIndex < 0 || targetIndex < 0) return;
  const [moved] = order.splice(sourceIndex, 1);
  order.splice(targetIndex, 0, moved);
  state.detailColumnOrder = order;
}
