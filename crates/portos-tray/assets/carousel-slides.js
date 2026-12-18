// Creates and draws the setup carousel's character slides.
"use strict";
window.createPortosCarouselSlides = ({ $, stage, slides, activeSlide, transition, isSpeaking, pointed, motion, ready }) => {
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
    const held = !!motion?.matches;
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
    if (slide === activeSlide()) {
      stage.dataset.ready = slide.agent.id;
      if (isSpeaking() && slide.agent.format === "character") slide.character?.state("speaking");
    } else {
      slide.character?.pause?.(true);
    }
    ready();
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
      pane.append(monogram(agent, "Not installed with this copy of Port OS Wifedive"));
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
    await transition(); // not while a slide is moving
    if (slide.dead) return;
    if (pack) {
      const turn = packs.then(() => mountPack(slide, box));
      packs = turn.catch(() => {});
      return turn;
    }
    mountVrm(slide, box, src);
  }

  function mountVrm(slide, box, src) {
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
    outline?.show(slide === activeSlide() && pointed());
    handle.state(slide === activeSlide() && isSpeaking() ? "speaking" : "idle");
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
    if (slide !== activeSlide() && slide.ready) handle.pause?.(true);
  }

  function dispose(slide) {
    slide.dead = true;
    slide.outline?.dispose();
    slide.character?.dispose();
    slide.character = null;
    slide.pane.remove();
    slides.delete(slide.agent.id);
  }

  return { slideFor, dispose, pose, restState };
};
