"use strict";
(() => {
  const $ = (id) => document.getElementById(id);
  const send = (action) => window.ipc.postMessage(action);
  const refresh = () => send("load");
  const labels = { active: "Active", queued: "Queued", done: "Done" };
  const errors = {
    unreadable: ["Your saved tasks couldn't be read", "Port OS Wifedive can't open the saved snapshot on this device."],
    failed: ["Couldn't load saved tasks", "Check that the droid is running, then try again."],
  };

  function text(tag, value, className) {
    const el = document.createElement(tag);
    if (className) el.className = className;
    el.textContent = value;
    return el;
  }

  function card(task) {
    const section = document.createElement("section");
    const row = document.createElement("div");
    row.className = "row";
    row.append(text("h2", task.title || "Untitled task"), text("span", labels[task.state], "state"));
    section.append(row);
    for (const note of task.notes) {
      const details = document.createElement("details");
      if (note.available === false) {
        details.append(text("summary", "Saved note unavailable on this device"));
        details.querySelector("summary").setAttribute("aria-disabled", "true");
        details.addEventListener("toggle", () => (details.open = false));
      } else {
        details.append(text("summary", note.title || "Untitled note"), text("p", note.body));
      }
      section.append(details);
    }
    return section;
  }

  window.portosTasks = (state) => {
    $("loading").hidden = true;
    const error = errors[state?.error] || (state?.tasks ? null : errors.failed);
    $("error").hidden = !error;
    if (error) {
      $("error-title").textContent = error[0];
      $("error-text").textContent = error[1];
    }
    const tasks = error ? [] : state.tasks;
    $("tasks").hidden = !tasks.length;
    $("tasks").replaceChildren(...tasks.map(card));
    $("none").hidden = !!error || !!tasks.length;
  };

  $("retry").onclick = () => {
    $("error").hidden = true;
    $("loading").hidden = false;
    refresh();
  };
  // Choosing the menu item again reads the latest snapshot.
  window.portosTasksReload = () => {
    $("loading").hidden = false;
    refresh();
  };
  refresh();
})();
