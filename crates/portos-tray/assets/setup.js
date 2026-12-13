// The tray's window (see crates/portos-tray/src/page.rs): Port OS starting,
// the agents carousel, Codex, the camera and done. The tray pushes state with
// window.portosSetup(state); the page posts commands with window.ipc.
"use strict";
(() => {
  const $ = (id) => document.getElementById(id);
  const send = (msg) => window.ipc.postMessage(JSON.stringify(msg));
  const VIEWS = ["setup", "agents", "boot"];
  const asked = new URLSearchParams(location.search).get("view");
  const view = VIEWS.includes(asked) ? asked : "setup";
  const SETUP = ["view-agents", "view-codex", "view-devices", "view-done"];
  // The setup alone has Sign in to Port OS, and it is required: the agent's
  // steps come once this computer is linked (the droid starts meanwhile).
  const SIGN_IN = view === "setup";
  const STAGES = SIGN_IN ? ["daemon", "cloud", "droid", "ready"] : ["daemon", "droid", "ready"];

  let step = 0; // the setup view's step, in SETUP
  let boot = { stage: "daemon" };
  let lastStage = "daemon"; // the step a failure happened in
  let ready = false;
  let cloud = null; // the sign-in's state from the tray: {state: unlinked|linking|linked|failed, ...}
  let cloudAsked = false;
  let cloudPressed = false; // Sign in was pressed in this window
  let cloudPoll = null; // the next look while the daemon waits for the sign-in
  let login = null;
  let agents = [];
  let current = null; // the droid's agent now
  let index = -1; // the agent shown
  let choosing = false;

  // ---- Views ------------------------------------------------------------

  function show(section) {
    document.querySelectorAll("body > section").forEach((s) => s.classList.toggle("on", s.id === section));
  }

  function render() {
    paint();
    carouselShown($("view-agents").classList.contains("on"));
  }

  function paint() {
    const failed = boot.stage === "failed";
    document.body.classList.toggle("failed", failed);
    const starting = !ready || view === "boot" || !signedIn();
    $("progress").hidden = starting || view !== "setup";
    $("footer").hidden = starting;
    if (starting) {
      // The header is the title alone: the stepper says where the start is.
      $("title").textContent = "Port OS";
      show("view-boot");
      return;
    }
    const agent = agents[index];
    const pick = agent ? (choosing ? `Setting up ${agent.name}...` : `Choose ${agent.name}`) : "Choose";
    if (view === "agents") {
      $("title").textContent = "Choose your agent";
      show("view-agents");
      $("back").hidden = true;
      $("next").textContent = pick;
      $("next").disabled = !agent || !agent.installed || choosing;
      return;
    }
    $("title").textContent = "Set up Port OS";
    show(SETUP[step]);
    document.querySelectorAll("#progress li").forEach((li, i) => li.classList.toggle("on", i <= step));
    // Done is "Done!" and the button that closes the window.
    $("back").hidden = step === 0 || step === SETUP.length - 1;
    const onAgents = SETUP[step] === "view-agents";
    $("next").textContent = onAgents ? pick : step === SETUP.length - 1 ? "Finish" : "Next";
    $("next").disabled = onAgents && (!agent || !agent.installed || choosing);
  }

  const signedIn = () => !SIGN_IN || cloud?.state === "linked";

  // The step the stepper is at: the start's, except that after Port OS has
  // started the setup waits at Sign in to Port OS until it is linked.
  function stageAt() {
    if (boot.stage === "failed") return lastStage;
    if (boot.stage === "daemon" || signedIn()) return boot.stage;
    return "cloud";
  }

  function renderBoot() {
    const failed = boot.stage === "failed";
    const signIn = !failed && stageAt() === "cloud";
    const cloudFailed = signIn && cloud?.state === "failed";
    const at = STAGES.indexOf(stageAt());
    const allDone = boot.stage === "ready" && signedIn();
    const steps = [...document.querySelectorAll("#boot-steps li")].filter((li) => !li.hidden);
    steps.forEach((li, i) => {
      // Sign in is done only once linked, even when a later step failed.
      const done = allDone || (i < at && (STAGES[i] !== "cloud" || signedIn()));
      li.className = done ? "done" : i === at ? (failed || cloudFailed ? "failed" : "active") : "";
      li.setAttribute("aria-current", i === at && !done && !failed ? "step" : "false");
    });
    renderCloud(signIn, cloudFailed);
    // A failed start: the error card says what went wrong and what to do
    // (errors.js), with the start's own words under Details.
    if (failed) window.PortosErrors.show($("boot-error"), { code: boot.reason, message: boot.message });
    else window.PortosErrors.hide($("boot-error"));
    // There is no heading: a screen reader hears the step the start is at,
    // or that it failed and the error card's title.
    const label = (i) => steps[i]?.textContent.trim() ?? "";
    const title = (card) => $(card).querySelector(".error-card-title")?.textContent.trim() ?? "";
    announce(
      failed
        ? `Port OS did not start. ${title("boot-error")}`
        : cloudFailed
          ? `Sign in to Port OS: ${title("cloud-error")}`
          : signIn && cloud?.state === "linking"
            ? cloud.mode === "device"
              ? "Sign in to Port OS: enter the code on your other device."
              : "Sign in to Port OS: finish signing in in your browser."
            : allDone
              ? "Port OS is ready."
              : `${label(at)}...`,
    );
    followCloud(signIn);
  }

  // Sign in to Port OS: Sign in opens the browser sign-in (the tray runs
  // it; the daemon has the address); the page says to finish in the
  // browser, with Open the page again. Sign in on another device shows the
  // daemon's code, small, with Copy. A failed sign-in is the error card,
  // with Try again; there is no way around it.
  function renderCloud(signIn, cloudFailed) {
    $("cloud-step").hidden = !signIn || cloudFailed;
    const linking = cloud?.state === "linking";
    const device = linking && cloud.mode === "device";
    $("cloud-text").textContent = device
      ? "Sign in on your phone or another computer. This window goes on by itself."
      : linking
        ? "Finish signing in in your browser. This window goes on by itself."
        : "Sign in with your Port OS account to finish setting up this computer.";
    $("cloud-sign-in").textContent = device ? "Sign in on this computer" : linking ? "Open the page again" : "Sign in";
    $("cloud-sign-in").className = linking ? "" : "primary";
    $("cloud-sign-in").disabled = cloud?.state === "starting";
    $("cloud-waiting").hidden = !device || !cloud.code;
    $("cloud-device").hidden = device;
    $("cloud-device").disabled = cloud?.state === "starting";
    if (device) {
      $("cloud-code").textContent = cloud.code;
      $("cloud-page").textContent = String(cloud.page || "").replace(/^https?:\/\//, "");
    }
    if (cloudFailed) window.PortosErrors.show($("cloud-error"), { code: cloud.error?.reason, message: cloud.error?.message });
    else window.PortosErrors.hide($("cloud-error"));
  }

  // Asks the tray for the sign-in's state when the step comes, then once a
  // second while the daemon waits for it.
  function followCloud(signIn) {
    if (!signIn) {
      clearTimeout(cloudPoll);
      cloudPoll = null;
      return;
    }
    if (!cloudAsked) {
      cloudAsked = true;
      send({ cmd: "cloud" });
    }
    if (cloud?.state === "linking" && !cloudPoll) {
      cloudPoll = setTimeout(() => {
        cloudPoll = null;
        send({ cmd: "cloud" });
      }, 1000);
    }
  }

  // Sign in, or Open the page again while the browser sign-in waits.
  function signIn() {
    if (cloud?.state === "linking" && cloud.mode === "browser") {
      send({ cmd: "cloud-reopen" });
      return;
    }
    cloudPressed = true;
    cloud = { state: "starting" };
    renderBoot();
    send({ cmd: "cloud-link" });
  }

  function signInElsewhere() {
    cloudPressed = true;
    cloud = { state: "starting" };
    renderBoot();
    send({ cmd: "cloud-device" });
  }

  // Tells a screen reader `text` (politely), once.
  function announce(text) {
    if ($("boot-live").textContent !== text) $("boot-live").textContent = text;
  }

  // ---- The agents carousel ------------------------------------------------
  //
  // One full-width slide per agent, moved by a swipe or drag, the arrow keys
  // (Home and End), the dots under it, or the chevrons at its sides. Each slide's
  // character is drawn live, as the droid will draw it: a VRM model, a
  // character pack, the droid's face, or the agent's initial when it cannot
  // be. A character stays drawn out of sight once shown (the last few), so
  // going back is instant; the next one is made ready while this one shows;
  // each VRM model is fetched once. A pack shows its still at once while it
  // loads.

  const stage = $("stage");
  const viewport = $("viewport");
  const player = $("player");
  const motion = window.matchMedia ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;
  const still = () => !!motion?.matches;
  const KEEP = 3; // characters kept drawn out of sight, besides the one shown
  const slides = new Map(); // agent id -> {agent, pane, character, face, ready, dead, used}
  let shown = null; // the slide shown
  let uses = 0;
  let settling = Promise.resolve(); // the slide transition running
  let finishing = null; // ends the slide transition running at once
  let vrmScript = null;
  let packScript = null;
  let packs = Promise.resolve(); // packs load one at a time (characters.js)
  const models = new Map(); // a VRM's URL -> a promise of a blob: URL of it

  // The VRM runtime, and outline.js (the character's outline only while
  // the pointer or the focus is on it; without it, it always shows).
  function loadVrm() {
    const script = (src) =>
      new Promise((resolve) => {
        const s = document.createElement("script");
        s.src = src;
        s.onload = () => resolve(true);
        s.onerror = () => resolve(false);
        document.head.appendChild(s);
      });
    vrmScript ??= Promise.all([script("vrm.js"), script("outline.js")]).then(() => !!window.echoVrm);
    return vrmScript;
  }

  // The droid's character pack loader (characters.js), for agents whose
  // character is a pack.
  function loadPacks() {
    packScript ??= new Promise((resolve) => {
      const s = document.createElement("script");
      s.src = "characters.js";
      s.onload = () => resolve(!!window.portosCharacters);
      s.onerror = () => resolve(false);
      document.head.appendChild(s);
    });
    return packScript;
  }

  // The model at `url`, fetched once for the page: the VRM runtime fetches
  // its model afresh each time, so it gets a blob: URL of this copy,
  // without its rim matcap.
  function model(url) {
    if (!models.has(url)) {
      const got = fetch(url)
        .then((r) => (r.ok ? r.blob() : Promise.reject(new Error(String(r.status)))))
        .then(rimless)
        .then((b) => URL.createObjectURL(b))
        .catch(() => url); // the runtime fails on it and the initial shows
      models.set(url, got);
    }
    return models.get(url);
  }

  // VRoid's models add a rim matcap (MToon's `_SphereAdd`; `matcapTexture`
  // in VRM 1.0): white where the surface turns away from the camera, a
  // glow on a dark scene. On the page's white, drawn without antialiasing,
  // it is a hard white line inside the outline, all along the silhouette.
  // The page's copy goes without it: the GLB's JSON chunk is written again
  // and its binary chunk kept as it is. Anything else is kept as it is.
  const GLB = 0x46546c67; // "glTF"
  const JSON_CHUNK = 0x4e4f534a; // "JSON"
  async function rimless(blob) {
    try {
      const head = new DataView(await blob.slice(0, 20).arrayBuffer());
      if (head.getUint32(0, true) !== GLB || head.getUint32(16, true) !== JSON_CHUNK) return blob;
      const length = head.getUint32(12, true);
      const gltf = JSON.parse(await blob.slice(20, 20 + length).text());
      let rims = 0;
      for (const m of gltf.extensions?.VRM?.materialProperties ?? []) {
        if (m?.textureProperties && "_SphereAdd" in m.textureProperties) {
          delete m.textureProperties._SphereAdd;
          rims++;
        }
      }
      for (const m of gltf.materials ?? []) {
        const mtoon = m?.extensions?.VRMC_materials_mtoon;
        if (mtoon && "matcapTexture" in mtoon) {
          delete mtoon.matcapTexture;
          rims++;
        }
      }
      if (!rims) return blob;
      const text = new TextEncoder().encode(JSON.stringify(gltf));
      const json = new Uint8Array(Math.ceil(text.length / 4) * 4).fill(0x20); // padded with spaces
      json.set(text);
      const rest = blob.slice(20 + length);
      const top = new DataView(new ArrayBuffer(20));
      top.setUint32(0, GLB, true);
      top.setUint32(4, head.getUint32(4, true), true);
      top.setUint32(8, 20 + json.length + rest.size, true);
      top.setUint32(12, json.length, true);
      top.setUint32(16, JSON_CHUNK, true);
      return new Blob([top, json, rest], { type: blob.type });
    } catch {
      return blob;
    }
  }

  // ---- Poses (poses.js) ---------------------------------------------------
  //
  // Each agent rests in its own pose while its slide is drawn: a VRM agent
  // in a looping emote the page hands the runtime by name (a data: URL of
  // its definition), back in it after each click's gesture; a character
  // pack in its state. With reduced motion a VRM pose holds still: one
  // frame, which also holds the bones the pose leaves out at the runtime's
  // idle rest (REST), so nothing sways.

  const POSES = window.portosPoses || {};
  // The runtime's idle rest (body.ts's rest pose and its idle stance), in
  // poses.js's degrees.
  const REST = {
    hips: [0, 15.5, 3.4],
    spine: [0, 0, -1.9],
    chest: [0, 0, -1],
    upperChest: [0, -0.7, 0],
    neck: [0, -1, -0.5],
    head: [0, -1.9, -1.2],
    leftShoulder: [0, 0, 0],
    rightShoulder: [0, 0, 0],
    leftUpperArm: [-5.7, 0, -75.6],
    rightUpperArm: [-5.7, 0, 75.6],
    leftLowerArm: [0, -18.3, 0],
    rightLowerArm: [0, 18.3, 0],
    leftHand: [0, -6.9, -6.9],
    rightHand: [0, 6.9, 6.9],
  };
  const poseUrls = new Map(); // an emote name -> a data: URL of its definition

  // The emote of pose `p` (an entry of poses.js), held still or not.
  function poseEmote(p, name, held) {
    const key = (t_ms, bones) => ({ t_ms, bones, hands: p.hands || {}, expressions: p.expressions || {} });
    if (held) {
      const bones = { ...REST, ...p.bones };
      return { format: 1, name, duration_ms: 1000, loop: false, keyframes: [key(0, bones), key(1000, bones)] };
    }
    const period = p.period || 6000;
    const drifted = {};
    for (const [bone, r] of Object.entries(p.bones)) {
      const d = p.drift?.[bone] || [0, 0, 0];
      drifted[bone] = r.map((v, i) => v + d[i]);
    }
    return { format: 1, name, duration_ms: period, loop: true, keyframes: [key(0, p.bones), key(period / 2, drifted), key(period, p.bones)] };
  }

  // The emote name of `agent`'s pose (a VRM agent's), if it has one.
  function pose(agent) {
    const p = POSES[agent.id];
    if (!p?.pose || !p.bones) return undefined;
    const held = still();
    const name = `pose_${p.pose}${held ? "_still" : ""}`;
    if (!poseUrls.has(name)) poseUrls.set(name, `data:application/json,${encodeURIComponent(JSON.stringify(poseEmote(p, name, held)))}`);
    return name;
  }

  // The state `agent`'s character rests in: a pack's pose, else idle.
  const restState = (agent) => (agent && POSES[agent.id]?.state) || "idle";

  // Puts a VRM slide's character in its pose.
  function strike(slide) {
    const name = slide.character && slide.agent.format !== "character" ? pose(slide.agent) : undefined;
    if (!name) return;
    slide.pane.dataset.pose = name;
    slide.character.emotion(name);
  }
  motion?.addEventListener?.("change", () => slides.forEach(strike));

  const idle = (f) => (window.requestIdleCallback ? requestIdleCallback(f, { timeout: 1500 }) : setTimeout(f, 200));
  const painted = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

  function monogram(agent, note) {
    const box = document.createElement("div");
    box.className = "monogram";
    const letter = document.createElement("span");
    letter.textContent = agent.name.slice(0, 1);
    box.append(letter);
    if (note) {
      const p = document.createElement("p");
      p.className = "note";
      p.textContent = note;
      box.append(p);
    }
    return box;
  }

  function droidFace() {
    const box = document.createElement("div");
    box.className = "face";
    box.innerHTML = '<div class="screen"><span class="eye"></span><span class="eye"></span></div>';
    return box;
  }

  // A new slide for `agent`, out of sight (`warming`: drawn off to the side
  // until its first frame, to be ready when it is shown).
  function slideFor(agent, state = "parked") {
    const pane = document.createElement("div");
    pane.className = `pane ${state}`;
    pane.dataset.agent = agent.id;
    stage.append(pane);
    const slide = { agent, pane, character: null, outline: null, face: null, ready: false, dead: false, used: 0 };
    slides.set(agent.id, slide);
    build(slide);
    return slide;
  }

  function drawn(slide) {
    if (slide.dead || slide.ready) return;
    slide.ready = true;
    slide.pane.classList.add("live");
    slide.pane.querySelector(".loading")?.remove();
    if (slide.pane.classList.contains("warming")) slide.pane.classList.replace("warming", "parked");
    slide.outline?.ready();
    if (slide === shown) {
      stage.dataset.ready = slide.agent.id;
      if (speaking && slide.agent.format === "character") slide.character?.state("speaking");
    } else {
      slide.character?.pause?.(true);
    }
    warm();
  }

  function broken(slide, box) {
    if (slide.dead) return;
    slide.character = null;
    slide.outline?.dispose();
    slide.outline = null;
    slide.pane.replaceChildren(monogram(slide.agent));
    slide.ready = true;
    if (box) box.remove();
    if (slide.pane.classList.contains("warming")) slide.pane.classList.replace("warming", "parked");
  }

  async function build(slide) {
    const { agent, pane } = slide;
    if (!agent.model) {
      slide.face = droidFace();
      pane.append(slide.face);
      slide.ready = true;
      pane.classList.add("live");
      return;
    }
    if (!agent.installed) {
      pane.append(monogram(agent, "Not installed with this copy of Port OS"));
      slide.ready = true;
      return;
    }
    const pack = agent.format === "character";
    const box = document.createElement("div");
    box.className = pack ? "view pack" : "view";
    pane.append(box);
    if (pack) {
      // Her still first, as the pack frames it; the live character after it
      // is on screen (a pack's first drawing can keep the page busy).
      await poster(agent, box);
    } else {
      const loading = document.createElement("div");
      loading.className = "loading";
      loading.textContent = `Loading ${agent.name}...`;
      pane.prepend(loading);
    }
    const [ok, src] = await Promise.all([pack ? loadPacks() : loadVrm(), pack ? null : model(agent.model)]);
    if (slide.dead) return;
    if (!ok) return broken(slide, box);
    await settling; // not while a slide is moving
    if (slide.dead) return;
    if (pack) {
      const turn = packs.then(() => mountPack(slide, box));
      packs = turn.catch(() => {});
      return turn;
    }
    // Drawn at twice the size and shown at half (unless the screen has the
    // pixels already): the runtime draws without antialiasing, and its thin
    // outline is a broken line at this size.
    const sharp = document.createElement("div");
    sharp.className = "sharp";
    sharp.style.setProperty("--ss", (window.devicePixelRatio || 1) >= 2 ? "1" : "2");
    box.append(sharp);
    let failed = false;
    const options = {
      stage: sharp,
      model: src,
      emote: (name) => poseUrls.get(name) || `agents/emotes/${encodeURIComponent(name)}`,
      seed: 7,
      ready: () => drawn(slide),
      failed: () => {
        failed = true;
        broken(slide, box);
      },
    };
    const mount = () => window.echoVrm.mount(options);
    const { character: handle, outline } = window.portosOutline ? window.portosOutline.mount(mount) : { character: mount(), outline: null };
    if (slide.dead || failed) {
      outline?.dispose();
      return handle.dispose();
    }
    slide.character = handle;
    slide.outline = outline;
    outline?.show(slide === shown && pointed());
    handle.state(slide === shown && speaking ? "speaking" : "idle");
    strike(slide);
  }

  // A pack's still, placed as the pack places its art (the loader's `fit`;
  // without it, its frame's crop scaled to fit, centred across and kept to
  // the top): its poster (`poster.png`, a frame of its renderer over the
  // crop, so the live character takes over where it stands), else its art.
  async function poster(agent, box) {
    const base = agent.model.slice(0, agent.model.lastIndexOf("/") + 1);
    let manifest;
    try {
      [manifest] = await Promise.all([fetch(agent.model).then((r) => r.json()), loadPacks()]);
    } catch {
      return;
    }
    const assets = manifest.assets || [];
    const still = assets.find((a) => a.path === "poster.png");
    const art = still || assets.find((a) => /\.(png|webp|jpe?g)$/i.test(a.path));
    const frame = manifest.frame;
    if (!art || !frame?.width || !frame?.height) return;
    const crop = frame.crop || { x: 0, y: 0, width: frame.width, height: frame.height };
    // The part of the art the image covers, in the art's pixels.
    const covers = still ? crop : { x: 0, y: 0, width: frame.width, height: frame.height };
    const url = base + art.path.split("/").map(encodeURIComponent).join("/");
    const img = new Image();
    img.src = url;
    try {
      await img.decode();
    } catch {
      return;
    }
    const layer = document.createElement("div");
    layer.className = "poster";
    layer.style.backgroundImage = `url("${url}")`;
    const place = () => {
      const w = box.clientWidth;
      const h = box.clientHeight;
      if (!w || !h) return;
      const s = Math.min(w / crop.width, h / crop.height);
      const f = window.portosCharacters?.fit?.(manifest, w, h) || { scale: s, x: w / 2 - (crop.x + crop.width / 2) * s, y: -crop.y * s };
      layer.style.backgroundSize = `${covers.width * f.scale}px ${covers.height * f.scale}px`;
      layer.style.backgroundPosition = `${f.x + covers.x * f.scale}px ${f.y + covers.y * f.scale}px`;
    };
    new ResizeObserver(place).observe(box);
    box.append(layer);
    await painted();
  }

  async function mountPack(slide, box) {
    const { agent } = slide;
    const base = agent.model.slice(0, agent.model.lastIndexOf("/") + 1);
    if (slide.dead) return;
    let handle;
    try {
      handle = await window.portosCharacters.load({
        stage: box,
        file: (path) => base + path.split("/").map(encodeURIComponent).join("/"),
        ready: () => drawn(slide),
        failed: () => broken(slide, box),
      });
    } catch {
      return broken(slide, box);
    }
    if (slide.dead) return handle.dispose();
    slide.character = handle;
    // Her first frame in her pose, as her poster shows her; a line she is
    // already saying takes over once it is drawn (drawn()).
    handle.state(restState(agent));
    if (slide !== shown && slide.ready) handle.pause?.(true);
  }

  function dispose(slide) {
    slide.dead = true;
    slide.outline?.dispose();
    slide.character?.dispose();
    slide.character = null;
    slide.pane.remove();
    slides.delete(slide.agent.id);
  }

  // Keeps the slide shown, its neighbours and KEEP others, packs first (a
  // pack's first drawing takes longest), then the last shown; the rest are
  // taken down.
  function trim() {
    const near = new Set([agents[index - 1]?.id, agents[index + 1]?.id]);
    const others = [...slides.values()].filter((s) => s !== shown && !near.has(s.agent.id) && !s.pane.classList.contains("warming"));
    const pack = (s) => (s.agent.format === "character" && s.character ? 1 : 0);
    others.sort((a, b) => pack(b) - pack(a) || b.used - a.used);
    others.slice(KEEP).forEach(dispose);
  }

  // Once the slide shown is drawn, its neighbours are made ready, one at a
  // time, the next first: a VRM drawn out of sight (a pack's first drawing
  // keeps the page busy, so it waits to be shown).
  function warm() {
    const at = index;
    idle(() => {
      if (at !== index || !shown?.ready || [...slides.values()].some((s) => s.pane.classList.contains("warming"))) return;
      const vrm = (a) => a && a.installed && a.model && a.format !== "character" && !slides.has(a.id);
      const near = [agents[index + 1], agents[index - 1]].find(vrm);
      if (near) slideFor(near, "warming");
    });
  }

  // Shows agents[index], sliding in from `dir` (1 from the right, -1 from
  // the left), from `from` pixels where a drag left it.
  function present(dir, from) {
    finishing?.();
    const agent = agents[index];
    const next = slides.get(agent.id) || slideFor(agent);
    const old = shown;
    shown = next;
    next.used = ++uses;
    outlined();
    delete stage.dataset.ready;
    next.pane.classList.remove("parked", "warming");
    next.character?.pause?.(false);
    if (next.ready) {
      if (next.character || next.face) stage.dataset.ready = agent.id;
      warm();
    }
    if (!old || old === next) {
      next.pane.style.transform = "";
      return trim();
    }
    const park = () => {
      finishing = null;
      next.pane.classList.remove("moving");
      next.pane.style.transform = "";
      old.pane.classList.remove("moving");
      old.pane.style.transform = "";
      if (old !== shown) {
        old.pane.classList.add("parked");
        old.character?.pause?.(true);
      }
      trim();
    };
    if (still() || !dir) return park();
    const w = viewport.clientWidth || 1;
    next.pane.classList.remove("moving");
    old.pane.classList.remove("moving");
    next.pane.style.transform = `translateX(${dir * w + from}px)`;
    old.pane.style.transform = `translateX(${from}px)`;
    void next.pane.offsetWidth;
    next.pane.classList.add("moving");
    old.pane.classList.add("moving");
    next.pane.style.transform = "translateX(0px)";
    old.pane.style.transform = `translateX(${-dir * w}px)`;
    settling = new Promise((resolve) => {
      let done = false;
      finishing = () => {
        if (done) return;
        done = true;
        park();
        resolve();
      };
      const end = finishing;
      old.pane.addEventListener("transitionend", end, { once: true });
      setTimeout(end, 600); // if the transition never ends (a hidden window)
    });
  }

  // The character's outline shows only while the pointer is over it (the
  // button over the character) or the keyboard focus is on it.
  let hovered = false;
  const pointed = () => hovered || $("hi").matches(":focus-visible");
  function outlined() {
    const on = pointed();
    slides.forEach((s) => s.outline?.show(s === shown && on));
  }
  $("hi").addEventListener("pointerenter", () => ((hovered = true), outlined()));
  $("hi").addEventListener("pointerleave", () => ((hovered = false), outlined()));
  $("hi").addEventListener("focus", outlined);
  $("hi").addEventListener("blur", outlined);

  // A drag that left the slide where it was: back into place.
  function settle() {
    if (!shown) return;
    if (!still()) shown.pane.classList.add("moving");
    shown.pane.style.transform = "translateX(0px)";
  }

  function go(i, from = 0) {
    if (!agents.length) return;
    const next = Math.max(0, Math.min(agents.length - 1, i));
    if (next === index) return settle();
    const dir = next > index ? 1 : -1;
    index = next;
    quiet();
    renderAgent();
    present(dir, from);
    render();
    greet();
  }

  function renderAgent() {
    const agent = agents[index];
    if (!agent) return;
    $("agent-name").textContent = agent.name;
    $("agent-about").textContent = agent.about;
    $("agent-current").hidden = agent.id !== current;
    $("hi").setAttribute("aria-label", `Say hi to ${agent.name}`);
    $("prev").hidden = index === 0;
    $("next-agent").hidden = index === agents.length - 1;
    $("slide").setAttribute("aria-label", `${agent.name}, ${index + 1} of ${agents.length}`);
    $("agents-live").textContent = `${agent.name}, ${index + 1} of ${agents.length}. ${agent.about}${agent.id === current ? " Your agent now." : ""}`;
    const dots = $("dots");
    if (dots.children.length !== agents.length) {
      dots.replaceChildren(
        ...agents.map((a, i) => {
          const b = document.createElement("button");
          b.setAttribute("role", "tab");
          b.setAttribute("aria-controls", "slide");
          b.setAttribute("aria-label", a.name);
          b.onclick = () => go(i);
          return b;
        }),
      );
    }
    [...dots.children].forEach((b, i) => {
      b.setAttribute("aria-selected", String(i === index));
      b.tabIndex = i === index ? 0 : -1;
    });
  }

  $("prev").onclick = () => go(index - 1);
  $("next-agent").onclick = () => go(index + 1);
  document.addEventListener("keydown", (e) => {
    if (!$("view-agents").classList.contains("on") || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.target.closest?.("input, textarea, select")) return;
    const to = { ArrowLeft: index - 1, ArrowRight: index + 1, Home: 0, End: agents.length - 1 }[e.key];
    if (to === undefined) return;
    e.preventDefault();
    const dots = $("dots").contains(document.activeElement);
    go(to);
    if (dots) $("dots").querySelector('[aria-selected="true"]')?.focus();
  });

  // A swipe or drag moves to the next or previous slide; a short one, or
  // one past the end, springs back.
  let drag = null;
  let dragged = false;
  viewport.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || e.target.closest(".toast, .chev")) return;
    drag = { id: e.pointerId, x: e.clientX, y: e.clientY, dx: 0, on: false, t: e.timeStamp };
  });
  viewport.addEventListener("pointermove", (e) => {
    if (!drag || e.pointerId !== drag.id) return;
    const dx = e.clientX - drag.x;
    if (!drag.on) {
      if (Math.abs(dx) < 8 || Math.abs(dx) < Math.abs(e.clientY - drag.y)) return;
      drag.on = true;
      viewport.setPointerCapture(e.pointerId);
      viewport.classList.add("dragging");
      shown?.pane.classList.remove("moving");
    }
    const edge = (dx > 0 && index === 0) || (dx < 0 && index === agents.length - 1);
    drag.dx = edge ? dx / 3 : dx;
    if (shown) shown.pane.style.transform = `translateX(${drag.dx}px)`;
  });
  const release = (e) => {
    if (!drag || e.pointerId !== drag.id) return;
    const d = drag;
    drag = null;
    if (!d.on) return;
    dragged = true;
    setTimeout(() => (dragged = false));
    viewport.classList.remove("dragging");
    const w = viewport.clientWidth || 1;
    const fast = Math.abs(d.dx) / Math.max(1, e.timeStamp - d.t) > 0.5 && Math.abs(d.dx) > 24;
    const step = d.dx < 0 ? 1 : -1;
    if ((Math.abs(d.dx) > w * 0.18 || fast) && agents[index + step]) go(index + step, d.dx);
    else settle();
  };
  viewport.addEventListener("pointerup", release);
  viewport.addEventListener("pointercancel", release);

  // ---- Lines: toasts under the face, in the agent's voice -----------------
  //
  // When a slide comes into view its first line pops up and plays, if the
  // page may play sound by itself (else its toast has a play button). A
  // click on the character says the next line, with a gesture. A toast goes
  // after its line, or after reading time without one; its × dismisses it
  // and stops the line.

  const EMOTES = ["wave", "happy", "nod"]; // in turn, a gesture with each line
  let audio = null; // {ctx, analyser, buf}
  let frame = 0;
  let toast = null; // {el, line, play, timer, hold, slide}
  let speaking = false;
  let turn = 0; // the line said last, of the agent shown
  let lastHi = -Infinity;
  let emotes = 0;
  let says = 0;
  let emoteTimer = 0;
  let greeted = false;

  function meter() {
    if (audio !== null) return audio;
    try {
      const ctx = new AudioContext();
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 1024;
      ctx.createMediaElementSource(player).connect(analyser);
      analyser.connect(ctx.destination);
      audio = { ctx, analyser, buf: new Float32Array(analyser.fftSize) };
    } catch {
      audio = false; // plays without moving the mouth
    }
    return audio;
  }

  function tick() {
    if (audio) {
      audio.analyser.getFloatTimeDomainData(audio.buf);
      let sum = 0;
      for (const v of audio.buf) sum += v * v;
      const level = Math.min(1, Math.sqrt(sum / audio.buf.length) * 6);
      const character = shown?.character;
      character?.mouth(level > 0.45 ? "open" : level > 0.15 ? "half" : "closed");
      character?.level?.(level);
      shown?.face?.style.setProperty("--level", level.toFixed(2));
    }
    frame = requestAnimationFrame(tick);
  }

  const reading = (text) => Math.min(10000, Math.max(3000, 1500 + text.length * 60));

  // Shows line `i` of the agent shown as a toast, and plays it.
  function say(i) {
    const agent = agents[index];
    const line = agent?.lines[i];
    if (!line) return;
    quiet();
    const el = document.createElement("div");
    el.className = "toast";
    el.dataset.agent = agent.id;
    el.dataset.line = String(i);
    const text = document.createElement("span");
    text.className = "say";
    text.textContent = line.text;
    const close = document.createElement("button");
    close.className = "dismiss";
    close.setAttribute("aria-label", "Dismiss");
    close.textContent = "×";
    const t = { el, line, play: null, timer: 0, hold: false, agent };
    if (line.clip) {
      const play = document.createElement("button");
      play.className = "play";
      play.setAttribute("aria-label", `Play ${agent.name} saying: ${line.text}`);
      play.textContent = "▶";
      play.onclick = () => (speaking ? player.pause() : start(t));
      t.play = play;
      el.append(play);
    }
    el.append(text, close);
    close.onclick = () => {
      const focus = el.contains(document.activeElement);
      if (toast === t) hide();
      if (focus) $("hi").focus();
    };
    // Kept while the pointer or focus is on it.
    el.addEventListener("pointerenter", () => hold(t, true));
    el.addEventListener("pointerleave", () => hold(t, false));
    el.addEventListener("focusin", () => hold(t, true));
    el.addEventListener("focusout", () => hold(t, false));
    $("toasts").replaceChildren(el);
    $("toast-live").textContent = `${agent.name}: ${line.text}`;
    toast = t;
    if (line.clip) start(t);
    else later(t, reading(line.text));
  }

  function start(t) {
    if (toast !== t) return;
    clearTimeout(t.timer);
    player.src = t.line.clip;
    const m = meter();
    m?.ctx.resume().catch(() => {});
    player.play().catch((e) => {
      if (toast !== t) return;
      // Not allowed to play by itself: the play button is there.
      if (e.name !== "NotAllowedError" && e.name !== "AbortError") {
        $("agents-note").textContent = `This sample cannot play here: ${e.message}`;
      }
      later(t, reading(t.line.text));
    });
  }

  function later(t, ms) {
    clearTimeout(t.timer);
    t.wait = ms;
    if (!t.hold) t.timer = setTimeout(() => toast === t && hide(), ms);
  }

  function hold(t, on) {
    t.hold = on;
    if (on) clearTimeout(t.timer);
    else if (!speaking && toast === t) later(t, 2000);
  }

  // Takes the toast away (fading, unless reduced motion).
  function hide() {
    const t = toast;
    if (!t) return;
    toast = null;
    clearTimeout(t.timer);
    if (speaking || !player.paused) player.pause();
    silent();
    $("toast-live").textContent = "";
    if (still()) return t.el.remove();
    t.el.classList.add("leaving");
    t.el.addEventListener("animationend", () => t.el.remove(), { once: true });
    setTimeout(() => t.el.remove(), 400);
  }

  // Stops any line and takes its toast away at once.
  function quiet() {
    if (!player.paused) player.pause();
    silent();
    if (toast) {
      clearTimeout(toast.timer);
      toast.el.remove();
      toast = null;
    }
    $("toast-live").textContent = "";
  }

  function silent() {
    cancelAnimationFrame(frame);
    const was = speaking;
    speaking = false;
    const character = shown?.character;
    character?.mouth("closed");
    character?.level?.(0);
    if (was) character?.state(restState(shown?.agent));
    shown?.face?.style.setProperty("--level", "0");
    if (toast?.play) {
      toast.play.textContent = "▶";
      toast.play.setAttribute("aria-label", `Play ${toast.agent.name} saying: ${toast.line.text}`);
    }
  }

  player.addEventListener("playing", () => {
    const t = toast;
    if (!t || !t.line.clip || !player.src.endsWith(t.line.clip)) return;
    speaking = true;
    t.el.dataset.played = "true";
    clearTimeout(t.timer);
    if (t.play) {
      t.play.textContent = "❚❚";
      t.play.setAttribute("aria-label", "Stop");
    }
    shown?.character?.state("speaking");
    cancelAnimationFrame(frame);
    tick();
  });
  player.addEventListener("pause", () => {
    if (!speaking) return;
    silent();
    if (toast) later(toast, 4000);
  });
  player.addEventListener("ended", () => {
    silent();
    if (toast) later(toast, 1500);
  });

  // The first line of the agent that came into view.
  function greet() {
    if (!greeted || !agents[index]) return;
    turn = 0;
    say(0);
  }

  // A click on the character: its next line, and a gesture.
  $("hi").onclick = () => {
    if (dragged || !agents[index]) return;
    const now = performance.now();
    if (now - lastHi < 600) return; // a double click says one line
    lastHi = now;
    const n = agents[index].lines.length;
    if (n) {
      turn = (turn + 1) % n;
      say(turn);
    }
    emote(EMOTES[emotes++ % EMOTES.length]);
    $("carousel").dataset.says = String(++says);
  };

  function emote(name) {
    clearTimeout(emoteTimer);
    const slide = shown;
    $("carousel").dataset.emote = name;
    try {
      slide?.character?.emotion?.(name);
    } catch {
      /* the line still plays */
    }
    if (slide?.face && !still()) {
      slide.face.classList.remove("emote");
      void slide.face.offsetWidth;
      slide.face.classList.add("emote");
    }
    // Then back to its pose (a VRM's), or to its state.
    emoteTimer = setTimeout(() => {
      delete $("carousel").dataset.emote;
      slide?.face?.classList.remove("emote");
      try {
        if (!slide?.dead) slide?.character?.emotion?.(slide.agent.format === "character" ? undefined : pose(slide.agent));
      } catch {
        /* nothing to stop */
      }
    }, 1900);
  }

  // Called by render(): greets when the carousel comes into view, and
  // stops talking when it goes.
  function carouselShown(on) {
    on = on && index >= 0;
    if (on === greeted) return;
    greeted = on;
    if (on) greet();
    else quiet();
  }

  // ---- From the tray -------------------------------------------------------

  function setAgents(a) {
    const first = index < 0;
    agents = a.list || [];
    current = a.current ?? null;
    if (first && agents.length) {
      index = Math.max(0, agents.findIndex((x) => x.id === current));
      renderAgent();
      present(0, 0);
    } else {
      renderAgent();
    }
    if (a.error) {
      choosing = false;
      window.PortosErrors.show($("agents-error"), { code: a.error.reason, message: a.error.message });
    }
    if (a.chosen) {
      choosing = false;
      const chosen = agents.find((x) => x.id === a.chosen);
      $("agents-live").textContent = `${chosen ? chosen.name : a.chosen} is your agent now.`;
      if (view === "agents") send({ cmd: "done" });
      else if (SETUP[step] === "view-agents") step += 1;
    }
  }

  // Called by the tray (see page.rs).
  window.portosSetup = (state) => {
    if (state.boot) {
      boot = state.boot;
      if (STAGES.includes(boot.stage) && boot.stage !== "ready") lastStage = boot.stage;
      ready = boot.stage === "ready";
      renderBoot();
    }
    if (state.cloud) {
      // A look that was on its way when Sign in was pressed does not undo it;
      // a sign-in that failed before this window opened is not this one's.
      const stale = (cloud?.state === "starting" && state.cloud.state === "unlinked") || (!cloudPressed && state.cloud.state === "failed");
      cloud = stale ? cloud ?? { state: "unlinked" } : state.cloud;
      renderBoot();
    }
    if (state.codex) {
      const c = state.codex;
      const dot = { "signed-in": "ok", missing: "bad", error: "bad" }[c.state] || "wait";
      // Signed in, the step is one line; otherwise how to fix it.
      const signedIn = c.state === "signed-in";
      $("view-codex").classList.toggle("ready", signedIn);
      $("h-codex").textContent = signedIn ? "You've already logged in! Using Codex." : "Codex";
      $("codex-dot").className = "dot " + dot;
      $("codex-message").textContent = c.message;
      // The droid could not start or sign in to Codex: the error card, with
      // Try again (Check again) and Open the droid.
      const failed = c.state === "error";
      $("codex-status").hidden = failed;
      $("codex-actions").hidden = failed;
      if (failed) window.PortosErrors.show($("codex-error"), { code: c.reason, message: c.message });
      else window.PortosErrors.hide($("codex-error"));
      login = c.login;
      $("codex-login").hidden = !login;
      if (login) $("codex-code").textContent = login.code;
    }
    if (typeof state.camera === "boolean") $("camera").checked = state.camera;
    if (typeof state.droid === "boolean") $("camera").disabled = !state.droid;
    if ("cameraError" in state) $("camera-error").textContent = state.cameraError || "";
    if (state.agents) setAgents(state.agents);
    render();
  };

  // ---- To the tray ---------------------------------------------------------

  $("boot-retry").onclick = () => {
    boot = { stage: "daemon" };
    lastStage = "daemon";
    renderBoot();
    render();
    send({ cmd: "retry" });
  };
  $("cloud-sign-in").onclick = signIn;
  $("cloud-retry").onclick = signIn;
  $("cloud-device").onclick = signInElsewhere;
  $("cloud-copy").onclick = () => {
    navigator.clipboard?.writeText($("cloud-code").textContent).then(() => ($("cloud-copy").textContent = "Copied"), () => {});
  };
  $("codex-refresh").onclick = () => {
    $("codex-message").textContent = "Checking Codex...";
    send({ cmd: "refresh" });
  };
  $("codex-retry").onclick = () => $("codex-refresh").click();
  $("codex-droid").onclick = () => send({ cmd: "open-droid" });
  $("codex-error-droid").onclick = () => send({ cmd: "open-droid" });
  // Try again chooses the agent shown again.
  $("agents-retry").onclick = () => $("next").click();
  $("codex-link").onclick = () => login && send({ cmd: "open-url", url: login.url });
  $("camera").onchange = (e) => {
    $("camera-error").textContent = "";
    send({ cmd: "camera", on: e.target.checked });
  };
  $("back").onclick = () => {
    step = Math.max(0, step - 1);
    render();
  };
  $("next").onclick = () => {
    const onAgents = view === "agents" || SETUP[step] === "view-agents";
    if (onAgents) {
      const agent = agents[index];
      if (!agent || choosing) return;
      quiet();
      choosing = true;
      window.PortosErrors.hide($("agents-error"));
      $("agents-note").textContent = "";
      render();
      send({ cmd: "choose", agent: agent.id });
      return;
    }
    if (step === SETUP.length - 1) send({ cmd: "done" });
    else {
      step += 1;
      render();
    }
  };

  document.querySelector('#boot-steps li[data-stage="cloud"]').hidden = !SIGN_IN;
  renderBoot();
  render();
  send({ cmd: "refresh" });
})();
