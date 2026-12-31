// The droid's page: shows the character (a character pack through
// characters.js, else Echo's VRM runtime, else glowing eyes), follows the worker's state over SSE, and carries
// the voice call over WebRTC or streams PCM to the local worker (pcm.js).
// During a WebRTC call it reads the realtime events on
// the `oai-events` data channel: the droid's transcript becomes subtitles
// (captions.js), and when the server cuts the droid off because the user
// talked over it (barge-in), its mouth closes and the rest of the cut reply
// is dropped. Both the Realtime API's events (`voice = "realtime"`) and
// GPT-Live's (`voice = "live"`) are read. With the `camera` setting the call
// also opens the camera: the brain's `camera` tool asks for what it sees
// now (a `look` event; the page posts a JPEG back), and on a Realtime API
// call the page also shows the model a frame each time the user starts
// speaking. The brain's `gesture` tool has the character play a gesture (a
// `gesture` event): a character pack plays the animation its manifest maps
// it to, the VRM runtime plays the emote of that name (fetched from
// /v1/emotes/<name>), or the eyes play a CSS animation of it.
// `body[data-gesture]` names the gesture playing, and `data-gestures`
// counts those played (for tests and the curious).
// The call button under the character says Talk (a click on it wakes the
// droid, as a click on the character does) or End call (the page hangs up
// and the worker ends the session, also while the call still connects).
// Short, quiet sounds, made here with Web Audio, say when a click wakes
// the droid, when the call connects and when it ends or fails.
// Another agent's session (`start-session`) is the one Talk opens: the
// page plays Talk's sound and makes the call, and the voice answers the
// agent's text in it (on the Realtime API, the page sends that text into
// the call; on GPT-Live, the worker does).
// Wifedive and the local Grok delegate share the input line under the
// droid (inputline.js), made on the first frame that carries it.
// The wifedive call is the worker's, not the page's: while one is up the
// frames carry its session and where it is (`call`), which the call button
// says (Connecting…, Listening, Thinking, Working, Paused, Call ended).
// Plain ES2020, no build step.
  // ---- Other agents' sessions ------------------------------------------------

  // The reply to a session another agent started with no voice (`voice =
  // "off"; "your code just finished"): bring the window forward (the native
  // window listens for "show"; a browser tab has no window.ipc) to show it.
  // With a voice, the call says the reply.
  let said = 0; // the last reply shown, by id
  function say(s) {
    if (!s || typeof s.id !== "number" || s.id <= said) return;
    said = s.id;
    try {
      window.ipc?.postMessage("show");
    } catch {
      /* no native window */
    }
  }

  // Another agent started a session: the sound a click on Talk makes.
  let woken = 0;
  function woke(n) {
    if (typeof n !== "number" || n <= woken) return;
    woken = n;
    earcon("wake");
  }

  // Another agent's text waits for the voice to be ready and quiet. For PCM
  // the worker translates it. On WebRTC the page asks for a reply itself
  // (Codex's appendText asks for none). The worker hears it was sent
  // (`/v1/call-text`) and stops sending it.
  let callTextSent = 0; // the last text sent, by id
  let callText = null; // {id, text, session}: waiting for the call
  function setCallText(t, session) {
    callText =
      t && typeof t.id === "number" && t.id > callTextSent && session ? { id: t.id, text: String(t.text || ""), session } : null;
    sendCallText();
  }

  function sendCallText() {
    const c = call;
    const t = callText;
    if (!t || !c || c.closed || !c.up || c.speaking || c.session !== t.session) return;
    if (!c.channel || c.channel.readyState !== (c.pcm ? WebSocket.OPEN : "open")) return;
    callText = null;
    callTextSent = t.id;
    try {
      if (c.pcm) {
        // The worker resolves and acknowledges this item on the socket.
        // A delayed page must not give a queued request a new timestamp.
        c.channel.send(JSON.stringify({ type: "text", id: t.id }));
        return;
      } else {
        c.channel.send(
          JSON.stringify({
            type: "conversation.item.create",
            item: { type: "message", role: "user", content: [{ type: "input_text", text: t.text }] },
          }),
        );
        c.channel.send(JSON.stringify({ type: "response.create" }));
      }
    } catch (err) {
      console.warn("droid: the text did not go into the call:", err);
      return;
    }
    post("/v1/call-text", String(t.id), "text/plain");
  }

  // ---- Coming forward ---------------------------------------------------------

  // `show-avatar` (the tray's click): a new number each time; the native
  // window listens for "show" and comes forward, even if minimized.
  let shown = 0;
  function show(n) {
    if (typeof n !== "number" || n <= shown) return;
    shown = n;
    try {
      window.ipc?.postMessage("show");
    } catch {
      /* no native window */
    }
  }

  // ---- Sounds ------------------------------------------------------------------

  // Echo's earcons, made here with Web Audio (no audio files), as quiet as
  // Echo's (a peak of 983/32767, about -30 dBFS): a rising two-tone (750
  // then 1000 Hz, 80 ms each) as a click wakes the droid, Echo's D major
  // chime as the call connects, the two-tone falling as the call ends, and
  // lower when it fails. The chime fades out at once when the droid starts
  // speaking. They play on this computer only, never into the call. Each
  // is announced as a `droid-earcon` event (`detail.kind`, and `played`:
  // false with the `sounds` setting off), for tests.
  const EARCON_PEAK = 983 / 32767;
  const EARCON_TONE_S = 0.08;
  const EARCON_FADE_S = 0.01;
  const EARCON_TONES = { wake: [750, 1000], end: [1000, 750], fail: [500, 375] };
  // Echo's connect chime: 20 ms frames, and the MIDI notes they play.
  const CHIME = [
    [9, [62]],
    [6, [69]],
    [12, [66, 74]],
    [8, [73]],
    [13, [69, 78]],
    [46, [62, 69, 74, 78]],
  ];
  let sounds = true; // the `sounds` setting, from the worker's frame
  let earcons = null; // {ctx, buffers, rest}
  let chimePlaying = null; // {gain, source}: faded out when the droid speaks

  // Two tones, each with 10 ms raised-cosine fades.
  function tonesBuffer(ctx, freqs) {
    const rate = ctx.sampleRate;
    const tone = Math.round(rate * EARCON_TONE_S);
    const fade = Math.round(rate * EARCON_FADE_S);
    const buffer = ctx.createBuffer(1, tone * freqs.length, rate);
    const data = buffer.getChannelData(0);
    freqs.forEach((hz, k) => {
      for (let i = 0; i < tone; i++) {
        const edge = Math.min(i, tone - 1 - i, fade);
        const env = (1 - Math.cos((Math.PI * edge) / fade)) / 2;
        data[k * tone + i] = EARCON_PEAK * env * Math.sin((2 * Math.PI * hz * i) / rate);
      }
    });
    return buffer;
  }

  // Each step's notes share the peak; 0.88 sin(p) - 0.12 sin(3p) each, with
  // a 10 ms attack and a 50 ms release.
  function chimeBuffer(ctx) {
    const rate = ctx.sampleRate;
    const frame = rate * 0.02;
    const total = CHIME.reduce((n, [frames]) => n + Math.round(frames * frame), 0);
    const buffer = ctx.createBuffer(1, total, rate);
    const data = buffer.getChannelData(0);
    const attack = rate * 0.01;
    const release = rate * 0.05;
    let at = 0;
    for (const [frames, notes] of CHIME) {
      const length = Math.round(frames * frame);
      const hz = notes.map((n) => 440 * Math.pow(2, (n - 69) / 12));
      const gain = EARCON_PEAK / notes.length;
      for (let i = 0; i < length; i++) {
        const edge = Math.min(Math.min(i, attack) / attack, Math.min(length - 1 - i, release) / release);
        const env = (1 - Math.cos(Math.PI * edge)) / 2;
        const t = (2 * Math.PI * i) / rate;
        let sum = 0;
        for (const f of hz) sum += 0.88 * Math.sin(t * f) - 0.12 * Math.sin(3 * t * f);
        data[at + i] = gain * env * sum;
      }
      at += length;
    }
    return buffer;
  }

  function earcon(kind) {
    window.dispatchEvent(new CustomEvent("droid-earcon", { detail: { kind, played: sounds } }));
    if (!sounds) return;
    try {
      if (!earcons) {
        const Ctx = window.AudioContext || window.webkitAudioContext;
        earcons = { ctx: new Ctx(), buffers: {}, rest: 0 };
      }
      const { ctx, buffers } = earcons;
      ctx.resume().catch(() => undefined);
      if (!buffers[kind]) buffers[kind] = kind === "connect" ? chimeBuffer(ctx) : tonesBuffer(ctx, EARCON_TONES[kind]);
      const source = ctx.createBufferSource();
      source.buffer = buffers[kind];
      const gain = ctx.createGain();
      source.connect(gain).connect(ctx.destination);
      source.start();
      if (kind === "connect") chimePlaying = { gain, source };
      source.onended = () => {
        if (chimePlaying && chimePlaying.source === source) chimePlaying = null;
      };
      // Quiet between sounds: the audio device is let go.
      clearTimeout(earcons.rest);
      earcons.rest = setTimeout(() => ctx.suspend().catch(() => undefined), source.buffer.duration * 1000 + 1000);
    } catch (err) {
      console.warn("droid: no sound:", err);
    }
  }

  // The droid's first words do not wait for the chime: it fades out.
  function duckChime() {
    if (!chimePlaying || !earcons) return;
    const { gain, source } = chimePlaying;
    chimePlaying = null;
    const now = earcons.ctx.currentTime;
    try {
      gain.gain.setTargetAtTime(0, now, 0.03);
      source.stop(now + 0.2);
    } catch {
      /* already stopped */
    }
  }

  // ---- Events from the worker ----------------------------------------------

  let line = null; // the input line (inputline.js), once a frame has one
  let textSession = false; // local task with the microphone off
  // The line's microphone starts the call when there is none (Talk, which
  // turns the microphone on) and its Stop ends one as End call does.
  const callButton = document.getElementById("call");
  function lineTalk() {
    if (callButton.dataset.mode === "end") post("/v1/mic", "on", "text/plain");
    else callButton.click();
  }
  function lineEnd() {
    if (callButton.dataset.mode === "end") callButton.click();
    else post("/v1/stop", "", "text/plain");
  }

  function applyCallNotice(code, session, phase) {
    if (session !== noticedSession) dismissedNotices.clear();
    noticedSession = session;
    if (code !== MICROPHONE_UNAVAILABLE) dismissedNotices.delete(MICROPHONE_UNAVAILABLE);
    const active = session && phase && phase !== "ended";
    const known = code === "SKYDIVE_STORE_UNREADABLE" || code === "SKYDIVE_HISTORY_REFUSED" || code === MICROPHONE_UNAVAILABLE;
    callNotice = active && known && !dismissedNotices.has(code) ? { code, notice: true } : null;
  }

  function apply(frame) {
    const local = Number.isSafeInteger(frame.line?.scope);
    document.body.classList.toggle("wifedive", !!frame.line && !local);
    document.body.classList.toggle("local-line", local);
    if (frame.line && !line && window.DroidInputLine) line = window.DroidInputLine.create({ post, talk: lineTalk, end: lineEnd });
    if (line) line.apply(frame.line, frame);
    window.DroidPerfPanel?.apply(frame.perf);
    show(frame.show);
    say(frame.say);
    woke(frame.wake);
    pcmVoice = frame.pcm === true;
    camera = frame.camera === true;
    cameraStills = camera && frame.camera_stills === true;
    setState(frame.state);
    caption = typeof frame.caption === "string" && frame.caption ? frame.caption : null;
    captionSpoken = frame.caption_spoken === true;
    reason = typeof frame.reason === "string" && frame.reason ? frame.reason : null;
    // Out of the error state, a dismissed error may show again next time.
    if (state !== "error") dismissed = null;
    renderCaption();
    renderLogin(frame.login);
    sounds = frame.sounds !== false;
    const session = frame.session || null;
    // The session a click was waiting for when the user hung up: end it too.
    if (session && session !== current && hangUpPending) {
      stopHangUpPending();
      hungUp = session;
      post("/v1/ended", pcmVoice ? session : "hang-up", "text/plain");
    }
    // The worker ended the session (or moved to another): close quietly.
    if (call && (frame.state === "idle" || !session || session !== call.session || pcmVoice !== call.pcm)) endCall(call, false);
    // A session that ended: briefly say so, unless it failed (the error
    // card says why).
    if (current && current !== session && !textSession && !(problem && problem.session === current)) {
      // The user's End call already sounded.
      if (current !== hungUp) earcon("end");
      holdStatus("Call ended", "ended", current, ENDED_MS);
    }
    if (session) stopConnecting();
    // A new session: the last failure is over.
    if (session && problem && problem.session !== session) problem = null;
    // A wifedive call that opens plays the connect chime, as the page's
    // own call does.
    const phase = typeof frame.call === "string" ? frame.call : null;
    applyCallNotice(frame.call_notice, session, phase);
    if (callPhase === "connecting" && phase && phase !== "connecting" && phase !== "ended") earcon("connect");
    callPhase = phase;
    current = session;
    voiceOn = frame.voice === true;
    // A voice retry would open the microphone after a failed text task.
    textFailure = local && state === "error" && (textSession || textFailure || !voiceOn);
    textSession = local && !!session && !voiceOn;
    starting = frame.starting === true;
    if (!session) refused = hungUp = null;
    maybeCall();
    setCallText(frame.call_text, session);
    renderProblem();
    renderStatus();
  }

  // A call for the session, when it listens and has none (and its last
  // call did not fail; a click lets it try again).
  function maybeCall() {
    if (voiceOn && state === "listening" && current && !call && refused !== current && hungUp !== current) startCall(current);
  }

  let backoff = 1000;
  function listen() {
    const events = new EventSource(url("/v1/events"));
    events.onopen = () => {
      backoff = 1000;
    };
    events.onmessage = (e) => {
      try {
        apply(JSON.parse(e.data));
      } catch (err) {
        console.warn("droid: bad frame:", err);
      }
    };
    events.addEventListener("gesture", (e) => {
      try {
        receiveGesture(JSON.parse(e.data));
      } catch (err) {
        console.warn("droid: bad gesture:", err);
      }
    });
    events.addEventListener("look", (e) => {
      try {
        look(JSON.parse(e.data).id);
      } catch (err) {
        console.warn("droid: bad look request:", err);
      }
    });
    // EventSource retries network errors itself; a refused stream is closed
    // for good, so reopen it with a backoff.
    events.onerror = () => {
      if (events.readyState !== EventSource.CLOSED) return;
      setTimeout(listen, backoff);
      backoff = Math.min(backoff * 2, 30000);
    };
  }

  // Memory: the window (portos-avatar) gets the page's JavaScript heap and
  // element count every 30 seconds, logs them, and trims or reloads the
  // page when it grows too large or reloads it when the reports stop
  // (portos_agent::memory). Trimming mounts the character again, which
  // drops its canvases, buffers and GPU context; never during a call.
  // `body[data-trims]` counts trims (for tests).
  const MEMORY_MS = 30000;
  function reportMemory() {
    const heap = performance.memory ? performance.memory.usedJSHeapSize : undefined;
    const nodes = document.getElementsByTagName("*").length;
    window.ipc?.postMessage("memory:" + JSON.stringify({ heap, nodes, call: !!call }));
  }
  window.addEventListener("portos-trim", () => {
    if (call || mounting || !character) return;
    document.body.dataset.trims = String(Number(document.body.dataset.trims || 0) + 1);
    showEyes();
    mountCharacter();
  });
  setTimeout(reportMemory, 5000);
  setInterval(reportMemory, MEMORY_MS);

  setState("idle");
  mountCharacter();
  listen();
