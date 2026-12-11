// Popups of the Results tree's ⋮ menu, which work on every record of one cluster or theme,
// whatever the Results filters. Quick analysis also opens from the Results pane's button, on
// the records of the details table. They keep nothing once closed.
//
// `context` comes from results.js: { jobId, headers, rowIndices, label, show, returnFocus },
// where show({ rowIndices, label, filters }) opens records in Results (filters cleared first)
// and returnFocus() is the element focused again when the popup closes.
import { exportPivotExcel, fetchPivot } from "./api.js";
import { createPivot, emptyPivotModel } from "./pivot.js";
import { escapeHtml } from "./utils.js";
import { bindWorkflowGeometry, fitWorkflowDialog } from "./workflow.js";

export const PEOPLE_FIELDS = ["Assignee Bus Name", "Resolved By Name"];

// Headers match whatever their case, spaces and punctuation: "Resolved by name" counts.
const normalize = (text) => String(text ?? "").toLocaleLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
export function findColumn(headers, name) {
  const wanted = normalize(name);
  return headers.findIndex((header) => normalize(header) === wanted);
}

// The distinct values of a one-field pivot with their record counts, most records first.
export function peopleCounts(pivot) {
  const count = Math.max(...(pivot.numericColumns || [1]));
  return pivot.rows
    .filter((row) => !row.total)
    .map((row) => ({ name: String(row.labels?.[0] ?? row.cells[0] ?? ""), records: Number(row.cells[count]) || 0, rowIndices: row.rowIndices || [] }))
    .sort((a, b) => b.records - a.records || a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true }));
}

const bound = new Set();
let returnFocus = null;

function rowDialog(id, onClose) {
  const dialog = document.getElementById(id);
  if (bound.has(id)) return dialog;
  bound.add(id);
  bindWorkflowGeometry(dialog, dialog.querySelector(".row-dialog-header"));
  dialog.querySelector("[data-close]").addEventListener("click", () => dialog.close());
  dialog.addEventListener("click", (event) => {
    const bounds = dialog.getBoundingClientRect();
    const outside = event.clientX < bounds.left || event.clientX > bounds.right || event.clientY < bounds.top || event.clientY > bounds.bottom;
    if (event.target === dialog && outside) dialog.close();
  });
  dialog.addEventListener("close", () => {
    onClose();
    // The menu entry that opened a popup is gone: focus returns to the row's ⋮ button.
    returnFocus?.()?.focus();
    returnFocus = null;
  });
  return dialog;
}

function show(dialog, selection, context) {
  returnFocus = context.returnFocus || (() => document.querySelector(`[data-workflow-key="${CSS.escape(rowKey(selection))}"]`));
  dialog.showModal();
  if (dialog.style.left) fitWorkflowDialog(dialog);
}

function scopeText(context) {
  return `${context.label} · ${context.rowIndices.length.toLocaleString()} records`;
}

// ---- Involved people ----
let peopleController = null;

export function openInvolvedPeople(selection, context) {
  const dialog = rowDialog("peopleDialog", () => {
    peopleController?.abort();
    peopleController = null;
  });
  peopleController?.abort();
  const controller = (peopleController = new AbortController());
  document.getElementById("peopleDialogScope").textContent = scopeText(context);
  const lists = document.getElementById("peopleLists");
  lists.innerHTML = "";
  for (const field of PEOPLE_FIELDS) {
    const column = findColumn(context.headers, field);
    const list = document.createElement("section");
    list.className = "people-list";
    list.setAttribute("aria-label", field);
    list.innerHTML = `<h3>${escapeHtml(field)}</h3><div class="people-list-summary muted"></div><div class="people-list-body" tabindex="0"></div>`;
    lists.append(list);
    const summary = list.querySelector(".people-list-summary");
    const body = list.querySelector(".people-list-body");
    if (column < 0) {
      summary.textContent = "Not in the source data";
      body.innerHTML = `<p class="people-missing">Field not available in the source data.</p>`;
      continue;
    }
    summary.textContent = "Counting…";
    fetchPivot(context.jobId, context.rowIndices, [column], [], null, controller.signal)
      .then((pivot) => {
        if (controller.signal.aborted) return;
        const people = peopleCounts(pivot);
        summary.textContent = `${people.length.toLocaleString()} distinct · ${pivot.recordCount.toLocaleString()} records`;
        body.innerHTML = people.length
          ? `<table><thead><tr><th scope="col">Name</th><th scope="col" class="numeric">Records</th></tr></thead><tbody>${people
              .map(
                ({ name, records }, index) =>
                  `<tr class="people-row" data-person="${index}" title="Show the records of ${escapeHtml(name || "(blank)")} in Results"><td>${name ? escapeHtml(name) : `<span class="muted">(blank)</span>`}</td><td class="numeric"><button class="people-link" type="button">${records.toLocaleString()}</button></td></tr>`
              )
              .join("")}</tbody></table>`
          : `<p class="people-missing">No records.</p>`;
        // A row shows exactly its records in Results, every Results filter cleared first.
        body.querySelectorAll(".people-row").forEach((row) =>
          row.addEventListener("click", () => {
            const person = people[Number(row.dataset.person)];
            dialog.close();
            context.show({ rowIndices: [...person.rowIndices], label: `Involved people: ${field} = ${person.name || "(blank)"}` });
          })
        );
      })
      .catch((error) => {
        if (controller.signal.aborted) return;
        summary.textContent = "";
        body.innerHTML = `<p class="people-missing">Could not count: ${escapeHtml(error.message)}</p>`;
      });
  }
  show(dialog, selection, context);
}

// ---- Quick analysis ----
// A pivot like the Pivot pane's, with a layout of its own that starts empty every time.
let quickPivot = null;

export function openQuickAnalysis(selection, context) {
  const dialog = rowDialog("quickAnalysisDialog", () => {
    quickPivot?.destroy();
    quickPivot = null;
    dialog.querySelectorAll('[data-pivot="table"], [data-pivot="fields"], [data-pivot="rows"], [data-pivot="columns"]').forEach((part) => (part.innerHTML = ""));
  });
  quickPivot?.destroy();
  const model = emptyPivotModel();
  const status = dialog.querySelector('[data-pivot="status"]');
  const openInResults = (records) => {
    dialog.close();
    context.show(records);
  };
  quickPivot = createPivot(() => dialog, model, {
    headers: () => context.headers,
    jobId: () => context.jobId,
    rowIndices: () => context.rowIndices,
    fetch: fetchPivot,
    // The row's records narrowed to the count's column; Results filters are cleared first.
    showCell: ({ row, columnFilters }) =>
      openInResults({ rowIndices: [...row.rowIndices], label: `Quick analysis: ${quickCellLabel(model, row, columnFilters)}`, filters: columnFilters }),
    showRows: ({ rowIndices, label }) => openInResults({ rowIndices, label: `Quick analysis: ${label}` }),
    export: async () => {
      if (!model.rows.length && !model.columns.length) {
        status.textContent = "Add at least one field to Rows or Columns before exporting.";
        return;
      }
      const button = dialog.querySelector('[data-pivot="export"]');
      button.disabled = true;
      button.textContent = "Exporting…";
      try {
        await exportPivotExcel(context.jobId, context.rowIndices, model.rows, model.columns);
      } catch (error) {
        status.textContent = `Export failed: ${error.message}`;
      } finally {
        button.disabled = false;
        button.textContent = "Export Pivot Excel";
      }
    },
  });
  document.getElementById("quickAnalysisScope").textContent = scopeText(context);
  quickPivot.bind();
  show(dialog, selection, context);
  quickPivot.render();
}

// The values a count stands for: its row's (none for the total) and its column's.
export function quickCellLabel(model, row, columnFilters) {
  const rowPart = row && !row.total && model.rows.length ? (row.labels?.length ? row.labels : row.cells).slice(0, model.rows.length) : [];
  const columnPart = columnFilters.map(({ selected }) => selected.map((value) => value || "(blank)").join(", "));
  const parts = [...rowPart.map((value) => value || "(blank)"), ...columnPart];
  if (parts.length) return parts.slice(0, 4).join(" / ");
  return row?.filteredTotal ? "filtered total" : "total";
}

function rowKey(selection) {
  return selection.type === "theme" ? `${selection.cluster}:${selection.theme}` : String(selection.cluster);
}

// A new result replaces the records the popups were opened on.
export function closeRowDialogs() {
  for (const id of ["peopleDialog", "quickAnalysisDialog"]) {
    const dialog = typeof document === "undefined" ? null : document.getElementById(id);
    if (dialog?.open) dialog.close();
  }
}
