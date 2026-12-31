(() => {
  const p = (window.__probe = { media: [], speaking: [], events: [], subtitles: [], frames: [], out: 0 });
  const now = performance.now.bind(performance);
  const starts = ["output_audio_buffer.started", "output_transcript.added"];
  let scriptedChannel = null;
  let acknowledged = 0;
  let cameraReady = false;
  let cameraPlaying;
  let firstImageSent = false;
  function syncVoiceStates() {
    const gates = window.__gatedBargeIn;
    if (!gates || scriptedChannel?.readyState !== "open" || p.out !== 0) return;
    const state = p.frames.at(-1)?.state;
    const first = acknowledged === 0 && state === "speaking"
      && p.events.filter((e) => e.type === "response.output_audio_transcript.delta").length >= 2
      && (!gates.camera || cameraReady);
    const gesture = acknowledged === 1 && gates.gesture && state === "speaking"
      && window.__gestures.played.some((g) => g.name === gates.gesture);
    const cut = acknowledged === (gates.gesture ? 2 : 1) && state === "listening"
      && p.events.some((e) => e.type === "output_audio_buffer.cleared")
      && (!gates.camera || firstImageSent);
    if (first || gesture || cut) {
      scriptedChannel.send(JSON.stringify({ type: first ? "probe.read" : gesture ? "probe.gesture" : "probe.cut" }));
      acknowledged++;
    }
  }
  const play = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function (...args) {
    const playing = play.apply(this, args);
    if (!(this instanceof HTMLVideoElement && this.srcObject instanceof MediaStream)) return playing;
    cameraPlaying = playing.then(() => {
      cameraReady = this.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA && this.videoWidth > 0 && this.videoHeight > 0;
      syncVoiceStates();
    });
    return cameraPlaying;
  };
  let read = false;
  // While the page's own `onmessage` runs: the index in `p.events` of the
  // message it handles.
  let handling = null;
  // For a call that times out: the page's warnings, and how its call went.
  const log = (window.__log = []);
  for (const k of ["warn", "error"]) {
    const f = console[k].bind(console);
    console[k] = (...a) => { log.push({ at: now(), k, text: a.map(String).join(" ") }); f(...a); };
  }
  const fetchLog = window.fetch;
  window.fetch = (u, o) => {
    const offer = /^\/v1\/call(\?|$)/.test(String(u));
    // The fake Codex asks for a picture immediately after answering the offer.
    // Start its script once the Y4M video is playing. An audio-only call,
    // including the missing-camera case, has no video to wait for.
    const r = offer && cameraPlaying ? cameraPlaying.then(() => fetchLog(u, o)) : fetchLog(u, o);
    if (offer) {
      log.push({ at: now(), k: "call" });
      r.then((res) => log.push({ at: now(), k: "call answered", text: String(res.status) }), (e) => log.push({ at: now(), k: "call failed", text: String(e) }));
    }
    return r;
  };
  const Pc = window.RTCPeerConnection;
  const setRemote = Pc.prototype.setRemoteDescription;
  Pc.prototype.setRemoteDescription = function (...a) {
    log.push({ at: now(), k: "answer set" });
    this.addEventListener("connectionstatechange", () => log.push({ at: now(), k: "pc", text: this.connectionState }));
    this.addEventListener("iceconnectionstatechange", () => log.push({ at: now(), k: "ice", text: this.iceConnectionState }));
    return setRemote.apply(this, a);
  };
  const md = navigator.mediaDevices;
  const gum = md.getUserMedia.bind(md);
  md.getUserMedia = (c) => { p.media.push(JSON.parse(JSON.stringify(c))); return gum(c); };
  const fetch0 = window.fetch;
  window.fetch = (u, o) => {
    if (!String(u).startsWith("/v1/speaking")) return fetch0(u, o);
    p.speaking.push({ at: now(), on: String(o && o.body) === "1", event: handling });
    p.out++;
    const r = fetch0(u, o);
    r.finally(() => {
      p.out--;
      queueMicrotask(syncVoiceStates);
    }).catch(() => undefined);
    return r;
  };
  const channel = RTCPeerConnection.prototype.createDataChannel;
  const onmessage = Object.getOwnPropertyDescriptor(RTCDataChannel.prototype, "onmessage");
  RTCPeerConnection.prototype.createDataChannel = function (...args) {
    const dc = channel.apply(this, args);
    scriptedChannel = dc;
    if (window.__gatedBargeIn?.camera) {
      const send = dc.send.bind(dc);
      dc.send = (data) => {
        send(data);
        if (!firstImageSent && JSON.parse(data).item?.content?.some((content) => content.type === "input_image")) {
          firstImageSent = true;
          // The encoder clears its in-flight flag before this microtask runs.
          queueMicrotask(syncVoiceStates);
        }
      };
    }
    dc.addEventListener("open", () => log.push({ at: now(), k: "channel open" }));
    dc.addEventListener("close", () => log.push({ at: now(), k: "channel closed" }));
    // Runs before the page's `onmessage` (set later), for the same message.
    let reading = null;
    dc.addEventListener("message", (e) => {
      reading = null;
      try {
        const type = JSON.parse(e.data).type;
        reading = p.events.push({ at: now(), type }) - 1;
        if (!window.__gatedBargeIn && !read && starts.includes(type)) {
          read = true;
          dc.send(JSON.stringify({ type: "probe.read" }));
        }
      } catch {}
    });
    let handler = null;
    Object.defineProperty(dc, "onmessage", {
      configurable: true,
      get: () => handler,
      set(f) {
        handler = f;
        const tagged = function (e) {
          handling = reading;
          try {
            return f.call(this, e);
          } finally {
            handling = null;
            if (window.__gatedBargeIn) queueMicrotask(syncVoiceStates);
          }
        };
        onmessage.set.call(dc, typeof f === "function" ? tagged : f);
      },
    });
    return dc;
  };
  const Source = window.EventSource;
  window.EventSource = function (...args) {
    const s = new Source(...args);
    s.addEventListener("message", (e) => {
      try { p.frames.push({ at: now(), state: JSON.parse(e.data).state }); } catch {}
      syncVoiceStates();
    });
    s.addEventListener("look", (e) => {
      p.cameraReadyAtLook = cameraReady;
      log.push({ at: now(), k: "look", text: e.data });
    });
    return s;
  };
  // Each line as the page sets it on the strip: before the page lays it out
  // (a mutation observer reads it only once the page's whole task is done).
  document.addEventListener("DOMContentLoaded", () => {
    if (window.__gatedBargeIn?.gesture) {
      // Let the gesture observer record the start before acknowledging it.
      const gesture = new MutationObserver(() => queueMicrotask(syncVoiceStates));
      gesture.observe(document.body, { attributes: true, attributeFilter: ["data-gesture"] });
    }
    const strip = document.getElementById("subtitle");
    const content = Object.getOwnPropertyDescriptor(Node.prototype, "textContent");
    let last = "";
    Object.defineProperty(strip, "textContent", {
      configurable: true,
      get() { return content.get.call(this); },
      set(v) {
        const text = v == null ? "" : String(v);
        if (text !== last) p.subtitles.push({ at: now(), text, event: handling });
        last = text;
        content.set.call(this, v);
      },
    });
  });
})();
