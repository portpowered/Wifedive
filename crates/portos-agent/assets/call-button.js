// Talk and End call share the same click handler for the button and shortcut.
"use strict";

window.PortosCallButton = {
  mount({ wake, hangUp, post }) {
    const callButton = document.getElementById("call");
    const callStatus = document.getElementById("call-status");
    let shortcutPress;
    callButton.addEventListener("click", (event) => {
      event.stopPropagation();
      const press = shortcutPress;
      shortcutPress = undefined;
      if (callButton.dataset.mode === "end") hangUp();
      else wake(press);
    });
    window.portosCallShortcut = (press) => {
      if (callButton.hidden) return;
      shortcutPress = press;
      callButton.click();
    };
    window.portosHotkeyReport = (report) => post("/v1/hotkey", JSON.stringify(report), "application/json");

    function render(status, kind, { end, hidden }) {
      const mode = end ? "end" : "talk";
      const name = end ? "End call" : "Talk";
      if (callButton.dataset.mode !== mode) {
        callButton.dataset.mode = mode;
        callButton.setAttribute("aria-label", name);
      }
      // Screen readers hear each change, as a polite live region; not while
      // signing in, where the sign-in card says what to do.
      const heard = document.body.classList.contains("login") ? "" : status || "";
      if (callStatus.textContent !== heard) callStatus.textContent = heard;
      const title = status ? `${name}: ${status}` : name;
      if (callButton.title !== title) callButton.title = title;
      if (status) {
        callButton.dataset.status = status;
        callButton.dataset.kind = kind;
      } else {
        delete callButton.dataset.status;
        delete callButton.dataset.kind;
      }
      callButton.hidden = hidden;
    }

    return {
      render,
      focus() {
        if (!callButton.hidden) callButton.focus();
      },
    };
  },
};
