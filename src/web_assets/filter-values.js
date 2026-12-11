// Value helpers shared by the Results table filters and the pivot filters.
export function compareDetailValues(left, right) {
  const leftText = String(left ?? "").trim();
  const rightText = String(right ?? "").trim();
  const leftNumber = Number(leftText);
  const rightNumber = Number(rightText);
  if (leftText && rightText && Number.isFinite(leftNumber) && Number.isFinite(rightNumber)) {
    return leftNumber - rightNumber;
  }
  return leftText.localeCompare(rightText, undefined, { numeric: true, sensitivity: "base" });
}

export function isDetailFilterActive(filter) {
  return Array.isArray(filter?.selected);
}

export function activeFilterValues(filter) {
  if (!Array.isArray(filter?.selected)) return null;
  return new Set(filter.selected.map(detailCellValue));
}

export function detailCellValue(value) {
  return String(value ?? "");
}

export function detailFilterSummary(filter) {
  if (!isDetailFilterActive(filter)) return "All";
  if (filter.selected.length === 0) return "None";
  if (filter.selected.length === 1) return filter.selected[0] || "(blank)";
  return `${filter.selected.length} selected`;
}

export function detailFilterLabel(value) {
  return value === "" ? "(blank)" : value;
}
