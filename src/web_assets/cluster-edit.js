// Merging clusters and creating a cluster by hand (see src/restructure.rs). Both ask for the
// new cluster's label in a popup that stays open, with the reason, when saving fails.
import { restructureClusters } from "./api.js";
import { state } from "./state.js";

// Who may change the clusters: anyone on their own unsaved analysis; on a saved one its
// owner or a SysAdmin, unless it is archived or in a series. Returns the reason when not allowed.
export function restructureRefusal() {
  if (state.role === "Read Only User") return "Read-only users cannot change clusters";
  if (!state.analysisId) return "";
  const analysis = state.shared?.analysis;
  if (!analysis) return "Loading the analysis";
  if (analysis.archived) return "Archived analyses cannot be changed";
  if (state.shared.series) return `This analysis belongs to the series “${state.shared.series}”, which tracks its clusters`;
  if (analysis.owner?.id !== state.user?.id && state.role !== "SysAdmin") return "Only the owner or a SysAdmin can change clusters";
  return "";
}

// Asks for the new cluster's label, then sends `change` with it. Resolves with the server's
// answer ({ cluster }), or null when cancelled.
export function newClusterDialog({ title, message, change }) {
  return new Promise((resolve) => {
    const dialog = document.createElement("dialog");
    dialog.className = "app-dialog compact cluster-edit-dialog";
    const heading = document.createElement("h2");
    heading.id = `dialog-${crypto.randomUUID()}`;
    heading.textContent = title;
    dialog.setAttribute("aria-labelledby", heading.id);
    const text = document.createElement("p");
    text.className = "dialog-message";
    text.textContent = message;
    const form = document.createElement("form");
    const field = document.createElement("label");
    field.className = "field";
    field.textContent = "Label of the new cluster";
    const input = document.createElement("input");
    input.required = true;
    input.maxLength = 500;
    input.autocomplete = "off";
    field.append(input);
    const error = document.createElement("p");
    error.className = "dialog-error";
    error.setAttribute("role", "alert");
    const actions = document.createElement("div");
    actions.className = "dialog-actions";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.textContent = "Cancel";
    const save = document.createElement("button");
    save.type = "submit";
    save.className = "primary";
    save.textContent = "Save";
    actions.append(cancel, save);
    form.append(field, error, actions);
    dialog.append(heading, text, form);
    let result = null, busy = false;
    cancel.onclick = () => { if (!busy) dialog.close(); };
    dialog.addEventListener("cancel", (event) => { if (busy) event.preventDefault(); });
    form.onsubmit = async (event) => {
      event.preventDefault();
      const label = input.value.trim();
      if (!label) { error.textContent = "Enter a label for the new cluster."; input.focus(); return; }
      busy = true;
      save.disabled = cancel.disabled = input.disabled = true;
      save.textContent = "Saving…";
      error.textContent = "";
      try {
        result = await restructureClusters({ ...change, label });
        dialog.close();
      } catch (failure) {
        error.textContent = failure.message;
        save.textContent = "Save";
        save.disabled = cancel.disabled = input.disabled = false;
        input.focus();
      } finally {
        busy = false;
      }
    };
    dialog.addEventListener("close", () => { dialog.remove(); resolve(result); }, { once: true });
    document.body.append(dialog);
    dialog.showModal();
    input.focus();
  });
}
