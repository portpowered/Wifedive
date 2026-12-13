// The VRM character's outline: never shown in the droid's window, and in the
// tray's Choose agent picker only while the pointer is over the character or
// it has the keyboard focus.
//
// VRoid's models give each MToon material a thin dark outline and a rim: a
// white matcap (MToon's `_SphereAdd`) and a rim colour. Echo's VRM runtime
// (vrm.js) keeps its scene to itself, so this finds it through three.js's
// devtools hook: three.js announces each scene it makes to
// `window.__THREE_DEVTOOLS__` (an "observe" event), and the runtime makes its
// scene inside mount(), so the scene announced during that call is the
// character's. When the model is added to the scene, before its first frame
// is drawn, each MToon material's outline width and rim colours are kept and
// set to 0; show(true) fades them back in over FADE_MS (at once with reduced
// motion), show(false) fades them out again. `level` says how far in they
// are, 0 to 1. A runtime that announces no scene draws as it always did.
//
// Sets `window.portosOutline = { mount(mount) }`. Plain ES2020, no build step.
"use strict";
(() => {
  if (window.portosOutline) return;
  const FADE_MS = 150;
  const motion = window.matchMedia ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;
  const hook = window.__THREE_DEVTOOLS__ || (window.__THREE_DEVTOOLS__ = new EventTarget());
  let announced = null;
  hook.addEventListener("observe", (e) => {
    if (e.detail && e.detail.isScene) announced = e.detail;
  });

  const rgb = (c) => (c && typeof c.r === "number" ? [c.r, c.g, c.b] : null);
  const scale = (c, from, t) => {
    if (!c || !from) return;
    c.r = from[0] * t;
    c.g = from[1] * t;
    c.b = from[2] * t;
  };

  function track(scene) {
    const kept = new Map(); // an MToon material -> its own outline and rim
    let level = 0;
    let target = 0;
    let raf = 0;
    let last = 0;

    function set(m, own, t) {
      m.outlineWidthFactor = own.width * t;
      // The outline pass is not drawn at all while it is off: drawn at width
      // 0 it could still leave dark specks along the edge.
      if (m.isOutline) m.visible = own.visible && t > 0;
      scale(m.matcapFactor, own.matcap, t);
      scale(m.parametricRimColorFactor, own.rim, t);
    }

    function keep(m) {
      if (!m || !m.isMToonMaterial || kept.has(m)) return;
      const own = {
        width: Number(m.outlineWidthFactor) || 0,
        visible: m.visible !== false,
        matcap: rgb(m.matcapFactor),
        rim: rgb(m.parametricRimColorFactor),
      };
      kept.set(m, own);
      set(m, own, level);
    }

    function find(root) {
      if (!root || typeof root.traverse !== "function") return;
      root.traverse((o) => {
        if (Array.isArray(o.material)) o.material.forEach(keep);
        else keep(o.material);
      });
    }

    const added = (e) => find(e.child);
    if (scene && typeof scene.addEventListener === "function") scene.addEventListener("childadded", added);

    function apply() {
      kept.forEach((own, m) => set(m, own, level));
    }

    function step(now) {
      raf = 0;
      const dt = last ? now - last : 16;
      last = now;
      const move = dt / FADE_MS;
      level = target > level ? Math.min(target, level + move) : Math.max(target, level - move);
      apply();
      if (level !== target) raf = requestAnimationFrame(step);
    }

    return {
      // The model is drawn: anything not caught as it was added.
      ready() {
        find(scene);
      },
      show(on) {
        target = on ? 1 : 0;
        if (motion && motion.matches) {
          if (raf) cancelAnimationFrame(raf);
          raf = 0;
          level = target;
          return apply();
        }
        if (!raf && level !== target) {
          last = 0;
          raf = requestAnimationFrame(step);
        }
      },
      get level() {
        return level;
      },
      get shown() {
        return target === 1;
      },
      get materials() {
        return kept.size;
      },
      dispose() {
        if (raf) cancelAnimationFrame(raf);
        raf = 0;
        if (scene && typeof scene.removeEventListener === "function") scene.removeEventListener("childadded", added);
        kept.clear();
      },
    };
  }

  window.portosOutline = {
    // Calls `mount` (the page's call to the runtime's mount()) and gives back
    // its character with the character's outline: { character, outline }.
    mount(mount) {
      announced = null;
      let character;
      let scene = null;
      try {
        character = mount();
      } finally {
        scene = announced;
        announced = null;
      }
      return { character, outline: track(scene) };
    },
  };
})();
