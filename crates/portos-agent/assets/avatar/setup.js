  const token = new URLSearchParams(location.search).get("t") || "";
  const url = (path) => `${path}?t=${encodeURIComponent(token)}`;
  const post = (path, body, type, lineScope) =>
    fetch(url(path) + (lineScope === undefined ? "" : "&line=" + encodeURIComponent(lineScope)), {
      method: "POST",
      body: body === undefined ? "" : body,
      headers: type ? { "Content-Type": type } : {},
      cache: "no-store",
    }).catch(() => undefined);

  const stage = document.getElementById("stage");
  const eyes = stage.querySelector(".eyes");
  const bubble = document.getElementById("bubble");
  const login = document.getElementById("login");
  const voice = document.getElementById("voice");
  const subtitle = document.getElementById("subtitle");
  const captions = window.DroidCaptions.create();

  // Our states as Echo's pack state names (packs/player.ts stateName; the VRM
  // runtime maps them to poses in vrm/pose.ts). "setup" is Echo's link-code
  // state: an idle pose while the sign-in code shows.
  const PACK_STATE = {
    setup: "setup",
    idle: "idle",
    listening: "listening",
    thinking: "thinking",
    speaking: "speaking",
    error: "error",
  };
