// A pivot over a set of records: field list, Rows and Columns drop zones, and the table with
// its own filters and sorting. The Pivot pane holds one, kept in `state`; the Quick analysis
// popup makes a new one each time it opens and throws it away when it closes.
//
// `root()` returns the element holding the pivot's parts, found by their data-pivot attribute
// (fields, rows, columns, table, status, export, menu, show-records). `model` holds the
// layout and view: rows, columns, filters, sort, openFilter, current, currentRows, requestId,
// selectedRowIndices, selectedLabel. `hooks` supplies the data and what a click on a count does:
//   headers()            column names, or null while nothing is loaded
//   jobId()              job or analysis the pivot is asked from
//   rowIndices()         records summarized
//   fetch(...)           fetchPivot(jobId, rowIndices, rows, columns, onProgress, signal)
//   showCell({pivot, row, filters, columnFilters})   a count was clicked
//   showRows({rowIndices, label})                   "Show underlying records"
//   export()             the export button was pressed
//   sizeFields           true: the field list ends at the bottom of the window
import { activeFilterValues, compareDetailValues, detailCellValue, detailFilterLabel, detailFilterSummary, isDetailFilterActive } from "./filter-values.js";
import { escapeHtml } from "./utils.js";

// Rows of the plain object `target` (state) seen under the model's names.
export function modelOver(target, names) {
  const model = {};
  for (const [name, key] of Object.entries(names)) {
    Object.defineProperty(model, name, { get: () => target[key], set: (value) => (target[key] = value), enumerable: true });
  }
  return model;
}

export function emptyPivotModel() {
  return {
    rows: [], columns: [], filters: {}, sort: null, openFilter: null,
    current: null, currentRows: [], requestId: 0, selectedRowIndices: null, selectedLabel: "",
  };
}

// The filters that select the records of one count: the row's values (none for the total
// row) and the values of the count's column.
export function pivotCellFilters(pivot, rowIndex, tableColumn, rowColumns, columnColumns) {
  const row = pivot.rows?.[rowIndex];
  if (!row || !(pivot.numericColumns || []).includes(tableColumn)) return [];

  const filters = [];
  if (!row.total) {
    rowColumns.forEach((column, index) => {
      const selected = row.rowFilterValues?.[index];
      if (selected) filters.push({ column, selected });
    });
  }
  filters.push(...pivotColumnFilters(pivot, tableColumn, rowColumns, columnColumns));
  return filters;
}

export function pivotColumnFilters(pivot, tableColumn, rowColumns, columnColumns) {
  const numericStart = rowColumns.length || 1;
  const columnFilterValues = pivot.columnFilterValues?.[tableColumn - numericStart];
  if (!columnFilterValues) return [];
  return columnColumns.flatMap((column, index) => {
    const selected = columnFilterValues[index];
    return selected ? [{ column, selected }] : [];
  });
}

// Pivot filters and sorting work on the finished pivot, the way the Results table's do.
// A column is known by its role and header, so its filter survives a recalculation that
// keeps the column (another Results filter, another field added).
function pivotColumnKeys(pivot) {
  const numeric = new Set(pivot.numericColumns || []);
  return pivot.headers.map((header, column) => `${numeric.has(column) ? "value" : "label"}:${header}`);
}

function pivotLabelCount(pivot) {
  return Math.min(pivot.headers.length, ...(pivot.numericColumns || []));
}

function comparePivotValues(left, right, numeric) {
  return numeric ? Number(left) - Number(right) : compareDetailValues(left, right);
}

// Rows passing every filter (but `except`'s), with each row's full value per column.
function filteredPivotRows(model, pivot, except = null) {
  const keys = pivotColumnKeys(pivot);
  const labelCount = pivotLabelCount(pivot);
  const filters = keys.map((key) => (key === except ? null : activeFilterValues(model.filters[key])));
  return pivot.rows
    .filter((row) => !row.total)
    .map((row) => ({ row, values: row.cells.map((cell, column) => (column < labelCount ? row.labels?.[column] ?? cell : cell)) }))
    .filter(({ values }) => filters.every((selected, column) => !selected || selected.has(values[column])));
}

// The rows on screen: filtered, sorted, labels repeated from the row above left blank,
// and a total of the rows shown.
export function pivotView(model, pivot) {
  const keys = pivotColumnKeys(pivot);
  const labelCount = pivotLabelCount(pivot);
  const numeric = new Set(pivot.numericColumns || []);
  let visible = filteredPivotRows(model, pivot);
  const sortColumn = keys.indexOf(model.sort?.key);
  if (sortColumn >= 0) {
    const direction = model.sort.direction === "desc" ? -1 : 1;
    visible = [...visible].sort(
      (a, b) => direction * comparePivotValues(a.values[sortColumn], b.values[sortColumn], numeric.has(sortColumn))
    );
  }
  const rows = visible.map(({ row, values }, index) => {
    const previous = visible[index - 1]?.values;
    const repeats = (column) => previous && values.slice(0, column + 1).every((value, i) => value === previous[i]);
    return { ...row, cells: values.map((value, column) => (column < labelCount && repeats(column) ? "" : value)) };
  });
  const total = pivot.rows.find((row) => row.total);
  const filtered = keys.some((key) => isDetailFilterActive(model.filters[key]));
  if (total && !filtered) rows.push(total);
  if (total && filtered) {
    rows.push({
      ...total,
      cells: total.cells.map((cell, column) =>
        numeric.has(column) ? String(visible.reduce((sum, { values }) => sum + Number(values[column] || 0), 0)) : cell
      ),
      rowIndices: visible.flatMap(({ row }) => row.rowIndices),
      filteredTotal: true,
    });
  }
  const all = pivot.rows.filter((row) => !row.total).length;
  return { pivot: { ...pivot, rows }, shown: visible.length, all, filtered };
}

// Puts a field at `index` of Rows or Columns (the end when omitted), taking it out of
// wherever it was; `index` counts the chips as they were shown while dragging.
// Returns whether the layout changed.
export function movePivotField(model, column, area, index) {
  if (!Number.isInteger(column) || !["rows", "columns"].includes(area)) return false;
  const before = JSON.stringify([model.rows, model.columns]);
  const current = model[area].indexOf(column);
  let at = Number.isInteger(index) ? index : model[area].length;
  if (current >= 0 && current < at) at -= 1;
  model.rows = model.rows.filter((item) => item !== column);
  model.columns = model.columns.filter((item) => item !== column);
  const list = [...model[area]];
  list.splice(Math.min(Math.max(at, 0), list.length), 0, column);
  model[area] = list;
  return JSON.stringify([model.rows, model.columns]) !== before;
}

function pivotRowLabel(row) {
  if (!row) return "selected pivot row";
  if (row.total) return row.filteredTotal ? "filtered pivot total" : "pivot total";
  const label = row.cells.filter((cell) => String(cell || "").trim()).slice(0, 3).join(" / ");
  return label || "selected pivot row";
}

export function createPivot(root, model, hooks) {
  const part = (name) => root()?.querySelector(`[data-pivot="${name}"]`);
  let controller = null;
  // The field or chip being dragged; dataTransfer cannot be read during dragover.
  let dragged = null;
  const cleanup = [];

  function render() {
    const headers = hooks.headers();
    if (!headers || !root()) return;
    const valid = (column) => Number.isInteger(column) && column >= 0 && column < headers.length;
    model.rows = model.rows.filter(valid);
    model.columns = model.columns.filter(valid).filter((column) => !model.rows.includes(column));
    renderFields(headers);
    part("rows").innerHTML = bucketItems(model.rows, headers, "rows");
    part("columns").innerHTML = bucketItems(model.columns, headers, "columns");
    renderTable();
    bindDrag();
    sizeFields();
  }

  // The Pivot pane's field list ends at the bottom of the window and scrolls on its own.
  function sizeFields() {
    const list = part("fields");
    if (!hooks.sizeFields || !list?.offsetParent) return;
    const top = list.getBoundingClientRect().top + window.scrollY;
    list.style.maxHeight = `${Math.max(200, window.innerHeight - top - 16)}px`;
  }

  function renderFields(headers) {
    const used = new Set([...model.rows, ...model.columns]);
    const list = part("fields");
    const scroll = list.scrollTop;
    list.innerHTML = headers
      .map(
        (header, column) =>
          `<button class="pivot-field${used.has(column) ? " used" : ""}" type="button" draggable="true" data-column="${column}" title="${escapeHtml(
            header
          )}">${escapeHtml(header)}</button>`
      )
      .join("");
    list.scrollTop = scroll;
  }

  function bucketItems(columns, headers, area) {
    if (!columns.length) return `<div class="pivot-empty">Drop fields here</div>`;
    return columns
      .map(
        (column) =>
          `<span class="pivot-chip" draggable="true" data-column="${column}" data-area="${area}" title="${escapeHtml(headers[column])}">
            <span>${escapeHtml(headers[column])}</span>
            <button class="pivot-remove" type="button" data-column="${column}" data-area="${area}" aria-label="Remove ${escapeHtml(
            headers[column]
          )}">x</button>
          </span>`
      )
      .join("");
  }

  function setStatus(text) {
    const status = part("status");
    if (status) status.textContent = text;
  }

  async function renderTable() {
    controller?.abort();
    controller = new AbortController();
    const rowIndices = hooks.rowIndices();
    const requestId = ++model.requestId;
    setStatus(`${rowIndices.length} records summarized`);
    const target = part("table");
    if (!model.rows.length && !model.columns.length) {
      model.current = null;
      target.innerHTML = `<div class="pivot-placeholder">Drag fields to Rows or Columns.</div>`;
      return;
    }

    target.innerHTML = `<div class="pivot-placeholder">Calculating pivot...</div>`;
    const started = performance.now();
    let latest = { phase: "Starting calculation", completed: 0, total: 0 };
    const progressTimer = setInterval(() => {
      if (requestId !== model.requestId || performance.now() - started < 5000) return;
      const elapsed = Math.floor((performance.now() - started) / 1000);
      const count = latest.total
        ? ` — ${latest.completed.toLocaleString()} of ${latest.total.toLocaleString()} (${Math.floor((latest.completed / latest.total) * 100)}%)`
        : "";
      setStatus(`${latest.phase}${count} · ${elapsed}s elapsed`);
    }, 250);
    try {
      const pivot = await hooks.fetch(hooks.jobId(), rowIndices, model.rows, model.columns, (p) => (latest = p), controller.signal);
      if (requestId !== model.requestId) return;
      model.current = pivot;
      pruneFilters(pivot);
      renderView();
    } catch (error) {
      if (requestId !== model.requestId) return;
      target.innerHTML = `<div class="pivot-placeholder">Pivot failed: ${escapeHtml(error.message)}</div>`;
    } finally {
      clearInterval(progressTimer);
    }
  }

  function pruneFilters(pivot) {
    const keys = new Set(pivotColumnKeys(pivot));
    for (const key of Object.keys(model.filters)) if (!keys.has(key)) delete model.filters[key];
    if (model.sort && !keys.has(model.sort.key)) model.sort = null;
    if (!keys.has(model.openFilter)) model.openFilter = null;
  }

  function renderView() {
    const pivot = model.current;
    const target = part("table");
    if (!pivot || !target) return;
    const view = pivotView(model, pivot);
    const keys = pivotColumnKeys(pivot);
    const numeric = new Set(pivot.numericColumns || []);
    model.currentRows = view.pivot.rows;
    setStatus(`${pivot.recordCount} records summarized` + (view.filtered ? ` · ${view.shown} of ${view.all} pivot rows shown` : ""));
    // Keep the scroll positions of the table and of an open filter list across the redraw.
    const scroll = [target.scrollLeft, target.scrollTop];
    const optionsScroll = target.querySelector(".pivot-filter-menu .column-filter-options")?.scrollTop;
    const head = pivot.headers
      .map((header, column) => {
        const key = keys[column];
        const filter = model.filters[key];
        const open = model.openFilter === key;
        const sorted = model.sort?.key === key;
        const sortLabel = !sorted ? "▴▾" : model.sort.direction === "desc" ? "▾" : "▴";
        return `<th class="pivot-th${numeric.has(column) ? " numeric" : ""}${open ? " filter-open" : ""}">
          <div class="column-head">
            <span class="column-title" title="${escapeHtml(header)}">${escapeHtml(header)}</span>
            <button class="column-sort pivot-sort${sorted ? " active" : ""}" type="button" data-pivot-column="${column}" title="Sort by ${escapeHtml(header)}">${sortLabel}</button>
            <button class="column-filter-button pivot-filter-button${isDetailFilterActive(filter) ? " active" : ""}" type="button" data-pivot-column="${column}" title="Filter ${escapeHtml(
          header
        )}" aria-haspopup="true" aria-expanded="${open}">${escapeHtml(detailFilterSummary(filter))}</button>
          </div>
          ${open ? filterMenu(pivot, column, header) : ""}
        </th>`;
      })
      .join("");
    const body = view.pivot.rows
      .map(
        (row, rowIndex) =>
          `<tr class="pivot-data-row${row.total ? " pivot-total-row" : ""}" data-pivot-row="${rowIndex}" tabindex="0">${row.cells
            .map((cell, column) => renderCell(cell, column, numeric.has(column)))
            .join("")}</tr>`
      )
      .join("");
    const none = view.shown ? "" : `<tr><td class="pivot-no-rows" colspan="${pivot.headers.length}">No pivot rows match the filters.</td></tr>`;
    target.innerHTML = `<table><thead><tr>${head}</tr></thead><tbody>${none}${body}</tbody></table>`;
    [target.scrollLeft, target.scrollTop] = scroll;
    const options = target.querySelector(".pivot-filter-menu .column-filter-options");
    if (options && optionsScroll != null) options.scrollTop = optionsScroll;
    bindRowSelection(target, view.pivot);
    bindColumnControls(target, pivot);
  }

  function filterValues(pivot, column) {
    const key = pivotColumnKeys(pivot)[column];
    const numeric = (pivot.numericColumns || []).includes(column);
    const values = new Set(filteredPivotRows(model, pivot, key).map(({ values }) => detailCellValue(values[column])));
    return [...values].sort((a, b) => comparePivotValues(a, b, numeric));
  }

  function filterMenu(pivot, column, header) {
    const filter = filterFor(pivotColumnKeys(pivot)[column]);
    const queryText = filter.query.trim().toLocaleLowerCase();
    const values = filterValues(pivot, column);
    const visibleValues = queryText ? values.filter((value) => detailFilterLabel(value).toLocaleLowerCase().includes(queryText)) : values;
    const selected = activeFilterValues(filter);
    const allVisibleSelected = visibleValues.length > 0 && visibleValues.every((value) => !selected || selected.has(value));
    return `<div class="column-filter-menu pivot-filter-menu" role="dialog" aria-label="Filter ${escapeHtml(header)}">
      <input class="column-filter-search pivot-filter-search" data-pivot-column="${column}" type="search" value="${escapeHtml(
      filter.query
    )}" placeholder="Search values" aria-label="Search ${escapeHtml(header)} values" />
      <div class="column-filter-actions">
        <button class="pivot-filter-clear" type="button" data-pivot-column="${column}" ${isDetailFilterActive(filter) ? "" : "disabled"}>Clear</button>
      </div>
      <div class="column-filter-options">
        <label class="column-filter-option column-filter-select-all" title="${allVisibleSelected ? "Deselect all visible values" : "Select all visible values"}">
          <input class="pivot-filter-visible" type="checkbox" data-pivot-column="${column}" ${visibleValues.length ? "" : "disabled"} ${
      allVisibleSelected ? "checked" : ""
    } />
          <span>Select All</span>
        </label>
        ${
          visibleValues.length
            ? visibleValues
                .map(
                  (value) => `<label class="column-filter-option" title="${escapeHtml(detailFilterLabel(value))}">
                    <input class="pivot-filter-value" type="checkbox" data-pivot-column="${column}" value="${escapeHtml(value)}" ${
                    !selected || selected.has(value) ? "checked" : ""
                  } />
                    <span>${escapeHtml(detailFilterLabel(value))}</span>
                  </label>`
                )
                .join("")
            : `<div class="column-filter-empty">No matching values</div>`
        }
      </div>
    </div>`;
  }

  function filterFor(key) {
    return (model.filters[key] ||= { selected: null, query: "", searchDeselected: false });
  }

  // Same behaviour as the Results filters: sort cycles ascending, descending, off; typing a
  // search first clears the selection; Select All acts on the values matching the search.
  function bindColumnControls(target, pivot) {
    const keys = pivotColumnKeys(pivot);
    const column = (element) => Number(element.dataset.pivotColumn);
    const redraw = (focus) => {
      renderView();
      if (focus === "search") {
        const input = target.querySelector(".pivot-filter-search");
        input?.focus();
        input?.setSelectionRange(input.value.length, input.value.length);
      }
    };
    target.querySelectorAll(".pivot-sort").forEach((button) =>
      button.addEventListener("click", (event) => {
        event.stopPropagation();
        const key = keys[column(button)];
        const current = model.sort?.key === key ? model.sort.direction : null;
        model.sort = current === null ? { key, direction: "asc" } : current === "asc" ? { key, direction: "desc" } : null;
        redraw();
      })
    );
    target.querySelectorAll(".pivot-filter-button").forEach((button) =>
      button.addEventListener("click", (event) => {
        event.stopPropagation();
        const key = keys[column(button)];
        model.openFilter = model.openFilter === key ? null : key;
        redraw(model.openFilter ? "search" : null);
      })
    );
    target.querySelectorAll(".pivot-filter-menu").forEach((menu) => menu.addEventListener("click", (event) => event.stopPropagation()));
    target.querySelectorAll(".pivot-filter-search").forEach((input) =>
      input.addEventListener("input", () => {
        const filter = filterFor(keys[column(input)]);
        if (input.value && !filter.query && !filter.searchDeselected) {
          filter.selected = [];
          filter.searchDeselected = true;
        }
        if (!input.value) filter.searchDeselected = false;
        filter.query = input.value;
        redraw("search");
      })
    );
    target.querySelectorAll(".pivot-filter-value").forEach((checkbox) =>
      checkbox.addEventListener("change", () => {
        const filter = filterFor(keys[column(checkbox)]);
        const values = activeFilterValues(filter) || new Set(filterValues(pivot, column(checkbox)));
        if (checkbox.checked) values.add(checkbox.value);
        else values.delete(checkbox.value);
        filter.selected = [...values];
        redraw();
      })
    );
    target.querySelectorAll(".pivot-filter-visible").forEach((checkbox) =>
      checkbox.addEventListener("change", () => {
        const filter = filterFor(keys[column(checkbox)]);
        const queryText = filter.query.trim().toLocaleLowerCase();
        const all = filterValues(pivot, column(checkbox));
        const visible = all.filter((value) => !queryText || detailFilterLabel(value).toLocaleLowerCase().includes(queryText));
        const values = activeFilterValues(filter) || new Set(all);
        const allSelected = visible.length > 0 && visible.every((value) => values.has(value));
        visible.forEach((value) => (allSelected ? values.delete(value) : values.add(value)));
        filter.selected = [...values];
        redraw();
      })
    );
    target.querySelectorAll(".pivot-filter-clear").forEach((button) =>
      button.addEventListener("click", () => {
        delete model.filters[keys[column(button)]];
        redraw("search");
      })
    );
  }

  // Counts open their records in Results with a single click, like the links in the Results table.
  function renderCell(cell, column, numeric) {
    const text = escapeHtml(cell);
    if (!numeric) return `<td title="${text}">${text}</td>`;
    const value = String(cell ?? "").trim();
    if (!value || value === "0") return `<td class="numeric">${text}</td>`;
    return `<td class="numeric"><button class="pivot-link" type="button" data-pivot-column="${column}" title="Show these records in Results">${text}</button></td>`;
  }

  function bindRowSelection(target, pivot) {
    target.querySelectorAll(".pivot-data-row").forEach((row) => {
      row.addEventListener("click", () => selectRow(row));
      row.addEventListener("contextmenu", (event) => {
        event.preventDefault();
        selectRow(row);
        showMenu(event.clientX, event.clientY);
      });
      row.addEventListener("keydown", (event) => {
        if (event.key === "Enter" && event.target === row) {
          selectRow(row);
          showSelectedRows();
        }
      });
    });
    target.querySelectorAll(".pivot-link").forEach((link) => {
      link.addEventListener("click", () => {
        const rowIndex = Number(link.closest(".pivot-data-row")?.dataset.pivotRow);
        const tableColumn = Number(link.dataset.pivotColumn);
        hideMenu();
        hooks.showCell({
          pivot,
          row: pivot.rows[rowIndex],
          filters: pivotCellFilters(pivot, rowIndex, tableColumn, model.rows, model.columns),
          columnFilters: pivotColumnFilters(pivot, tableColumn, model.rows, model.columns),
        });
      });
    });
  }

  function selectRow(row) {
    root().querySelectorAll(".pivot-data-row.selected").forEach((item) => item.classList.remove("selected"));
    row.classList.add("selected");
    const pivotRow = model.currentRows[Number(row.dataset.pivotRow)];
    model.selectedRowIndices = pivotRow?.rowIndices || [];
    model.selectedLabel = pivotRowLabel(pivotRow);
  }

  function showMenu(x, y) {
    const menu = part("menu");
    menu.classList.remove("hidden");
    // Inside a dialog, fixed positions are taken from the dialog when it is transformed; it is not.
    const bounds = menu.getBoundingClientRect();
    menu.style.left = `${Math.min(x, window.innerWidth - bounds.width - 8)}px`;
    menu.style.top = `${Math.min(y, window.innerHeight - bounds.height - 8)}px`;
    menu.querySelector("button")?.focus();
  }

  function hideMenu() {
    part("menu")?.classList.add("hidden");
  }

  function showSelectedRows() {
    if (!Array.isArray(model.selectedRowIndices)) return;
    hideMenu();
    hooks.showRows({ rowIndices: [...model.selectedRowIndices], label: model.selectedLabel });
  }

  // Fields, chips and remove buttons are recreated on every render, so they are bound each time.
  function bindDrag() {
    root().querySelectorAll(".pivot-field, .pivot-chip").forEach((item) => {
      item.addEventListener("dragstart", (event) => {
        if (event.target.closest(".pivot-remove")) {
          event.preventDefault();
          return;
        }
        dragged = Number(item.dataset.column);
        event.dataTransfer.effectAllowed = "move";
        event.dataTransfer.setData("text/plain", item.dataset.column);
        item.classList.add("dragging");
      });
      item.addEventListener("dragend", () => {
        dragged = null;
        item.classList.remove("dragging");
        clearDropMarkers();
      });
    });
    root().querySelectorAll(".pivot-remove").forEach((button) => {
      button.addEventListener("click", () => remove(Number(button.dataset.column), button.dataset.area));
    });
  }

  // Where a drop lands among a zone's chips: before the first chip that is below the pointer's
  // line, or on its line and right of the pointer. Chips wrap, so lines are checked first.
  function dropIndex(zone, event) {
    const chips = [...zone.querySelectorAll(".pivot-chip")];
    const index = chips.findIndex((chip) => {
      const bounds = chip.getBoundingClientRect();
      return event.clientY < bounds.top || (event.clientY <= bounds.bottom && event.clientX < bounds.left + bounds.width / 2);
    });
    return index < 0 ? chips.length : index;
  }

  function showDropMarker(zone, index) {
    clearDropMarkers();
    zone.classList.add("drag-over");
    const chips = zone.querySelectorAll(".pivot-chip");
    if (index < chips.length) chips[index].classList.add("drop-before");
    else chips[chips.length - 1]?.classList.add("drop-after");
  }

  function clearDropMarkers() {
    root()?.querySelectorAll(".pivot-drop-zone.drag-over").forEach((zone) => zone.classList.remove("drag-over"));
    root()
      ?.querySelectorAll(".pivot-chip.drop-before, .pivot-chip.drop-after")
      .forEach((chip) => chip.classList.remove("drop-before", "drop-after"));
  }

  function move(column, area, index) {
    if (movePivotField(model, column, area, index)) render();
  }

  function remove(column, area) {
    if (area === "rows" || area === "columns") model[area] = model[area].filter((item) => item !== column);
    render();
  }

  function listen(target, type, handler, options) {
    target.addEventListener(type, handler, options);
    cleanup.push(() => target.removeEventListener(type, handler, options));
  }

  // The drop zones, menu and export button stay in place: bind them once. Binding them on
  // every render stacked listeners, so one drop sent 2, 4, 8… pivot requests.
  function bind() {
    root().querySelectorAll(".pivot-drop-zone").forEach((zone) => {
      listen(zone, "dragover", (event) => {
        if (dragged === null) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = "move";
        showDropMarker(zone, dropIndex(zone, event));
      });
      listen(zone, "dragleave", (event) => {
        if (!zone.contains(event.relatedTarget)) clearDropMarkers();
      });
      listen(zone, "drop", (event) => {
        if (dragged === null) return;
        event.preventDefault();
        const index = dropIndex(zone, event);
        const column = dragged;
        dragged = null;
        clearDropMarkers();
        move(column, zone.dataset.pivotArea, index);
      });
    });
    const showRecords = part("show-records");
    if (showRecords) listen(showRecords, "click", showSelectedRows);
    const exportButton = part("export");
    if (exportButton) listen(exportButton, "click", () => hooks.export());
    listen(document, "click", (event) => {
      if (!event.target.closest(".pivot-context-menu")) hideMenu();
      if (model.openFilter != null && !event.target.closest(".pivot-filter-menu, .pivot-filter-button")) {
        model.openFilter = null;
        renderView();
      }
    });
    if (hooks.sizeFields) listen(window, "resize", sizeFields);
  }

  function destroy() {
    controller?.abort();
    model.requestId += 1;
    cleanup.splice(0).forEach((undo) => undo());
  }

  return { render, renderView, bind, destroy, move, hideMenu };
}
