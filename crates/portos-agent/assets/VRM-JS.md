# vrm.js (vendored)

`vrm.js` is Echo's VRM character runtime, built from portos-echo and checked in here so the
desktop avatar page needs no build step. It sets `window.echoVrm = { mount(options) }`; the
contract is `web/screen/src/vrm/api.ts` in portos-echo.

| | |
|---|---|
| Source | portos-echo `web/screen/src/vrm/runtime.ts` |
| portos-echo commit | `67d50c5477c40f13b0743cffaedb363b7c9ed7e1` |
| three | 0.187.0 |
| @pixiv/three-vrm | 3.6.1 |
| esbuild | 0.27.7 |

## Rebuild

From a copy of portos-echo `web/screen` (or the checkout itself), with Node 24:

```sh
npm ci
npx esbuild src/vrm/runtime.ts --bundle --format=iife --target=es2020 --minify \
  --legal-comments=eof --outfile=<portos-desktop>/crates/portos-agent/assets/vrm.js
```

These are the options `web/screen/tools/build.mjs` uses for `dist/vrm.js`. Update the commit and
versions above when you rebuild.

## Local patch

One change is made to the built file by hand, until portos-echo has it: the runtime's `resize()`
(run by its `ResizeObserver` on the stage) draws a frame after `renderer.setSize`. Setting the size
clears the canvas, and the frame loop draws at most 10 to 30 times a second, so without it the
character was blank for a frame or more each time the window was resized. In `runtime.ts` that is a
`renderer.render(scene, camera)` at the end of `resize()`, when the renderer and its layers exist and
the runtime has not failed or been disposed. In the minified file it follows
`S.updateProjectionMatrix()` in the function the `ResizeObserver` is given. Make it again after a
rebuild; `a_vrm_character_is_never_blank_while_resized_and_crops_to_its_head` in
`crates/portos/tests/agent_window.rs` fails without it.

## Licenses

- three.js: MIT (Copyright 2010-2026 three.js authors)
- @pixiv/three-vrm: MIT (Copyright 2019-2026 pixiv Inc.)
- portos-echo VRM runtime: Apache-2.0

The bundle keeps the libraries' license comments at the end of the file (`--legal-comments=eof`).

## The outline

`outline.js` turns the character's MToon outline and rim off: for good in the droid's window, and
until the pointer is over it in the tray's Choose agent. The runtime's API does not expose its scene, so it finds
it through three.js's devtools hook (`window.__THREE_DEVTOOLS__`, an `observe` event for each
`THREE.Scene`). Check that a rebuilt bundle still announces its scene there.
