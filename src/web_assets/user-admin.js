// Sysadmin: the User Admin popup maintains the user list (APP_EMAIL_ALLOWLIST), either as an
// editable list or as the JSON text itself. The server checks every save and refuses edits
// based on an outdated version of the file.
import { askDialog } from "./ui.js";
import { json, post, node, listPanel } from "./list-ui.js";

const ROLES = ["User", "Read Only User", "SysAdmin"];
const MODE_NOTES = {
  allowlist: "Only the people on this list can sign in. Changes apply immediately.",
  "proxy-jwt": "Everyone signed in by the proxy can use the app. This list only assigns roles; people not listed are Users. Changes apply immediately.",
  "proxy-jwt-listed": "Only the people on this list can use the app; the proxy signs them in. Changes apply immediately.",
  entra: "This list assigns roles to people who sign in with Entra; people not listed are Users. Changes apply immediately.",
};

const textOf = (users) => `${JSON.stringify(users.map(({ email, name, role }) => role && role !== "User" ? { email, name, role } : { email, name }), null, 2)}\n`;

// The JSON text as list rows; throws a message naming the entry when the list cannot show it.
function rowsOf(text) {
  let value;
  try { value = JSON.parse(text); } catch (e) { throw Error(`The JSON is not valid: ${e.message}`); }
  if (!Array.isArray(value)) throw Error("The JSON must be a list: [ { \"email\": …, \"name\": … }, … ]");
  return value.map((entry, index) => {
    const number = index + 1;
    if (!entry || typeof entry !== "object" || Array.isArray(entry)) throw Error(`Entry ${number} must be an object with email and name.`);
    const unknown = Object.keys(entry).filter((key) => !["email", "name", "role"].includes(key));
    if (unknown.length) throw Error(`Entry ${number} has a field the list does not know: ${unknown.join(", ")}.`);
    const role = entry.role ?? "User";
    if (!ROLES.includes(role)) throw Error(`Entry ${number}: the role must be ${ROLES.join(", ")}.`);
    return { email: String(entry.email ?? ""), name: String(entry.name ?? ""), role };
  });
}

// The Sysadmin pane's section for the user list, with the button that opens the popup.
export function userAdminSection() {
  const section = node("section", null, "static-data user-admin-section");
  const { panel, controls, error, list } = listPanel("users", "Users");
  list.remove();
  const open = node("button", "User Admin", "primary");
  open.type = "button";
  open.onclick = () => { error.textContent = ""; openUserAdmin().catch((e) => { error.textContent = e.message; }); };
  controls.append(open);
  panel.insertBefore(node("p", "Maintain who may sign in and each person's role (User, Read Only User, SysAdmin) in the user list file, as a list or as JSON.", "job-metadata static-intro"), controls);
  section.append(panel);
  return section;
}

export async function openUserAdmin() {
  const dialog = node("dialog", null, "app-dialog user-admin-dialog");
  const heading = node("h2", "User Admin");
  heading.id = `dialog-${crypto.randomUUID()}`;
  dialog.setAttribute("aria-labelledby", heading.id);
  const note = node("p", null, "job-metadata");
  const problem = node("p", null, "dialog-error");
  const tabs = node("div", null, "user-admin-tabs");
  tabs.setAttribute("role", "group");
  tabs.setAttribute("aria-label", "Edit as");
  const listTab = node("button", "List"), textTab = node("button", "JSON");
  for (const tab of [listTab, textTab]) tab.type = "button";
  tabs.append(listTab, textTab);

  const listPanel = node("div", null, "user-admin-list");
  const search = node("input");
  search.type = "search";
  search.placeholder = "Find by email or name";
  search.setAttribute("aria-label", "Find users");
  const add = node("button", "Add user");
  add.type = "button";
  const counter = node("span", null, "job-metadata");
  const listBar = node("div", null, "toolbar");
  listBar.append(search, add, counter);
  const tableWrap = node("div", null, "table-wrap user-admin-table");
  listPanel.append(listBar, tableWrap);

  const textPanel = node("div", null, "user-admin-text");
  const text = node("textarea");
  text.spellcheck = false;
  text.setAttribute("aria-label", "User list as JSON");
  textPanel.append(text);

  const error = node("p", null, "dialog-error");
  error.setAttribute("role", "alert");
  const status = node("p", null, "job-metadata");
  status.setAttribute("role", "status");
  const actions = node("div", null, "dialog-actions");
  const reload = node("button", "Reload"), close = node("button", "Close"), save = node("button", "Save", "primary");
  for (const b of [reload, close, save]) b.type = "button";
  actions.append(reload, close, save);
  dialog.append(heading, note, problem, tabs, listPanel, textPanel, error, status, actions);
  document.body.append(dialog);

  // `rows` is the list being edited; `listChanged`/`textChanged` say which view holds edits not
  // yet copied to the other one.
  let data = null, rows = [], view = "list", listChanged = false, textChanged = false, dirty = false, busy = false;
  const me = () => data?.me || "";
  const changed = () => { dirty = true; status.textContent = ""; };

  function showView(next) {
    view = next;
    listTab.setAttribute("aria-pressed", String(view === "list"));
    textTab.setAttribute("aria-pressed", String(view === "text"));
    listPanel.hidden = view !== "list";
    textPanel.hidden = view !== "text";
  }

  function drawRows() {
    const filter = search.value.trim().toLowerCase();
    const table = node("table"), headRow = node("tr");
    for (const title of ["Email", "Name", "Role", ""]) headRow.append(node("th", title));
    const thead = node("thead"), tbody = node("tbody");
    thead.append(headRow);
    let shown = 0;
    rows.forEach((row, index) => {
      if (filter && !`${row.email} ${row.name}`.toLowerCase().includes(filter)) return;
      shown++;
      const tr = node("tr");
      const email = node("input");
      email.type = "email";
      email.value = row.email;
      email.setAttribute("aria-label", `Email of entry ${index + 1}`);
      email.oninput = () => { row.email = email.value; listChanged = true; changed(); };
      const name = node("input");
      name.value = row.name;
      name.maxLength = 200;
      name.setAttribute("aria-label", `Name of entry ${index + 1}`);
      name.oninput = () => { row.name = name.value; listChanged = true; changed(); };
      const role = node("select");
      role.setAttribute("aria-label", `Role of entry ${index + 1}`);
      for (const r of ROLES) role.append(new Option(r, r));
      role.value = row.role;
      role.onchange = () => { row.role = role.value; listChanged = true; changed(); };
      const remove = node("button", "Delete");
      remove.type = "button";
      remove.title = `Delete ${row.email || "this entry"}`;
      remove.onclick = () => { rows.splice(index, 1); listChanged = true; changed(); drawRows(); };
      const emailCell = node("td");
      emailCell.append(email);
      if (row.email.trim().toLowerCase() === me()) {
        emailCell.className = "is-me";
        emailCell.append(node("small", " you"));
      }
      const nameCell = node("td"), roleCell = node("td"), removeCell = node("td");
      nameCell.append(name);
      roleCell.append(role);
      removeCell.append(remove);
      tr.append(emailCell, nameCell, roleCell, removeCell);
      tbody.append(tr);
    });
    table.append(thead, tbody);
    tableWrap.replaceChildren(table);
    if (!rows.length) tableWrap.append(node("p", "Nobody is on the list.", "dashboard-empty"));
    counter.textContent = filter ? `${shown} of ${rows.length} users` : `${rows.length} users`;
  }

  function show(value, message = "") {
    data = value;
    dirty = listChanged = textChanged = false;
    const mode = value.mode === "proxy-jwt" && value.listedOnly ? "proxy-jwt-listed" : value.mode;
    note.textContent = `${MODE_NOTES[mode] || MODE_NOTES.entra} File: ${value.path}`;
    problem.textContent = value.problem ? `The file does not pass the checks: ${value.problem} Repair it in the JSON view.` : "";
    text.value = value.text;
    rows = value.users ? value.users.map((u) => ({ email: u.email, name: u.name, role: u.role || "User" })) : [];
    listTab.disabled = !value.users;
    drawRows();
    showView(value.users ? view : "text");
    error.textContent = "";
    status.textContent = message;
  }

  async function load(message) {
    const value = await json("api/admin/users");
    if (!value.available) {
      note.textContent = "No user list is configured. Set APP_EMAIL_ALLOWLIST to the path of its JSON file and restart the application.";
      for (const e of [tabs, listPanel, textPanel, reload, save]) e.hidden = true;
      return;
    }
    show(value, message);
  }

  async function run(action) {
    if (busy) return;
    busy = true;
    for (const b of [reload, save]) b.disabled = true;
    error.textContent = "";
    try { await action(); } catch (e) { error.textContent = e.message; } finally {
      busy = false;
      for (const b of [reload, save]) b.disabled = false;
    }
  }

  async function discardOk() {
    return !dirty || askDialog("Discard changes", "Your changes to the user list are not saved. Discard them?", { confirmLabel: "Discard" });
  }

  listTab.onclick = () => {
    if (view === "list") return;
    if (textChanged) {
      try { rows = rowsOf(text.value); } catch (e) { error.textContent = e.message; return; }
      textChanged = false;
      drawRows();
    }
    error.textContent = "";
    showView("list");
  };
  textTab.onclick = () => {
    if (view === "text") return;
    if (listChanged) { text.value = textOf(rows); listChanged = false; }
    error.textContent = "";
    showView("text");
  };
  text.oninput = () => { textChanged = true; changed(); };
  search.oninput = drawRows;
  add.onclick = () => {
    search.value = "";
    rows.push({ email: "", name: "", role: "User" });
    listChanged = true;
    changed();
    drawRows();
    tableWrap.querySelector("tbody tr:last-child input")?.focus();
  };
  reload.onclick = () => run(async () => { if (await discardOk()) await load("Reloaded."); });
  save.onclick = () => run(async () => {
    const body = view === "list"
      ? { version: data.version, users: rows.map(({ email, name, role }) => ({ email, name, role })) }
      : { version: data.version, text: text.value };
    show(await json("api/admin/users", post(body)), "Saved. The changes apply immediately.");
  });
  close.onclick = async () => { if (!busy && await discardOk()) dialog.close(); };
  dialog.addEventListener("cancel", (event) => { event.preventDefault(); close.onclick(); });
  dialog.addEventListener("close", () => dialog.remove(), { once: true });

  showView("list");
  dialog.showModal();
  await run(() => load());
}
