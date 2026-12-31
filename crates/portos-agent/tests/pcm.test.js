// A worker double for pcm.rs. Keep the real browser microphone, audio graph,
// clock, subtitles, button, HTTP requests and SSE frames.
(() => {
  const check = (ok, message) => {
    if (!ok) throw new Error(message);
  };
  const until = async (what, ready) => {
    const deadline = performance.now() + 6000;
    while (!ready()) {
      check(performance.now() < deadline, "Timed out waiting for " + what);
      await new Promise(requestAnimationFrame);
    }
  };
  let stream;
  const devices = navigator.mediaDevices;
  const capture = devices.getUserMedia.bind(devices);
  const snapshots = [];
  devices.getUserMedia = async (constraints) => {
    const media = await capture(constraints);
    if (constraints.audio) stream = media;
    else snapshots.push(media);
    return media;
  };
  const posts = [];
  const request = window.fetch;
  window.fetch = (path, options) => {
    if (options?.method === "POST") posts.push([new URL(path, location.href).pathname, options.body]);
    return request(path, options);
  };
  const posted = (path, body) => posts.some(([p, b]) => p === path && b === body);
  const commands = [];
  const packets = [];
  let voice;
  window.WebSocket = class {
    static OPEN = 1;
    constructor(url) {
      this.url = new URL(url);
      this.readyState = WebSocket.OPEN;
      this.bufferedAmount = 0;
      voice = this;
    }
    send(data) {
      if (typeof data === "string") commands.push(JSON.parse(data));
      else packets.push(new Int16Array(data.slice(0))); // the worklet reuses the original
    }
    emit(message) {
      this.onmessage({ data: message instanceof ArrayBuffer ? message : JSON.stringify(message) });
    }
    close() {
      this.readyState = 3;
    }
  };

  async function run() {
    await until("voice connection", () => voice?.onmessage);
    const { protocol, host, pathname, searchParams } = voice.url;
    check(host === location.host && protocol === "ws:" && pathname === "/v1/voice", "unexpected voice endpoint");
    check(searchParams.get("t") === new URLSearchParams(location.search).get("t"), "missing page token");
    check(searchParams.get("session") === "s-1", "wrong session");
    check(!stream.getVideoTracks().length && !snapshots.length, "opened the camera");
    check(!packets.length && !commands.length, "sent before ready");
    const bubble = document.getElementById("bubble");
    const preparation = { type: "preparing", ready_ms: 160000 };
    const timers = [];
    const schedule = window.setTimeout;
    window.setTimeout = (fn, ms) => {
      timers.push(ms);
      return schedule(fn, ms);
    };
    try {
      voice.emit({ type: "preparing", ready_ms: -1 });
      voice.emit({ type: "preparing", ready_ms: 999999 });
      voice.emit(preparation);
      voice.emit(preparation);
    } finally {
      window.setTimeout = schedule;
    }
    check(timers.length === 1 && timers[0] === 165000, "account startup can extend the watchdog only once");
    check(bubble.classList.contains("shown") && bubble.textContent.includes("Connecting to Grok"), "slow setup not shown");
    check(!packets.length && !commands.length && !posted("/v1/call-up", ""), "preparing acted like ready");
    voice.emit({ type: "ready" });
    voice.emit({ type: "ready" });
    voice.emit(preparation);
    check(!bubble.classList.contains("shown"), "stale account status after ready");
    for (const code of ["GROK_ACCOUNT_UNAVAILABLE", "GROK_AGENT_REFUSED", "GROK_UNREACHABLE", "GROK_VOICE_INVALID"]) {
      const card = window.PortosErrors.describe({ code });
      check(card.known && !!card.fix && !card.what.includes("voice list"), "missing Grok guidance for " + code);
    }
    check(posted("/v1/call-up", "") && !posted("/v1/call-text", "5"), "the worker must acknowledge queued PCM text");
    check(commands.length === 1 && commands[0].type === "text" && commands[0].id === 5 && !("text" in commands[0]), "wrong text");
    await until("the first microphone packet", () => packets.length > 0);
    await until("non-silent microphone samples", () => packets.some((packet) => packet.some((n) => Math.abs(n) > 100)));
    check(packets.every((packet) => packet.length === 320), "wrong 20 ms frame size");

    voice.emit({ type: "reconnecting", active: true });
    check(document.body.innerText.includes("Reconnecting"), "lost connection not shown");
    voice.emit({ type: "reconnecting", active: false });
    const count = packets.length;
    await until("resumed capture", () => packets.length > count);
    voice.emit({ type: "item", id: "first" });
    voice.emit({ type: "transcript", delta: "Hello" });
    voice.emit({ type: "transcript_done", text: "Hello there." });
    voice.emit(new Int16Array(16000 * 5).fill(5000).buffer);
    voice.emit({ type: "item", id: "second" });
    voice.emit(new Int16Array(16000).fill(5000).buffer);
    await until("playback", () => posted("/v1/speaking", "1") && document.getElementById("subtitle").textContent === "Hello there.");
    voice.emit({ type: "clear" });
    await until("barge-in", () => posted("/v1/speaking", "0"));
    const cut = commands.filter((c) => c.type === "truncate");
    check(cut.length === 2 && cut[0].item === "first" && cut[0].played_ms < 5000, "first item was not trimmed");
    check(cut[1].item === "second" && cut[1].played_ms === 0, "unheard item was not dropped");

    document.getElementById("call").click();
    await until("hang-up", () => posted("/v1/ended", "s-1"));
    check(stream.getTracks().every((track) => track.readyState === "ended") && voice.readyState === 3, "call leaked resources");
    return "passed";
  }
  let earlyResize = false;
  window.readyForSnapshot = async () => {
    await until("the last session", () => voice?.onmessage && voice.url.searchParams.get("session") === "s-4");
    check(!stream.getVideoTracks().length && !snapshots.length, "opened the camera without a request");
    // Deliver a resize during startup, before the video has a frame. Restore
    // the actual browser track after the waiting code has handled that event.
    const play = HTMLVideoElement.prototype.play;
    HTMLVideoElement.prototype.play = async function () {
      HTMLVideoElement.prototype.play = play;
      const source = this.srcObject;
      this.srcObject = null;
      await Promise.resolve();
      earlyResize = this.readyState < HTMLMediaElement.HAVE_CURRENT_DATA;
      this.dispatchEvent(new Event("resize"));
      await Promise.resolve();
      this.srcObject = source;
      return play.call(this);
    };
    voice.emit({ type: "ready" });
    return "ready";
  };
  window.testPcmClose = async (session) => {
    await until("another voice connection", () => voice?.onmessage && voice.url.searchParams.get("session") === session);
    const problem = document.getElementById("problem");
    if (session === "s-4") {
      check(earlyResize, "did not exercise a resize before the first camera frame");
      check(snapshots.length === 1 && snapshots[0].getVideoTracks()[0].readyState === "ended", "snapshot leaked camera");
      check(stream.getAudioTracks()[0].readyState === "live", "snapshot stopped speech");
      voice.emit(new Int16Array(3200).fill(5000).buffer);
      voice.emit({ type: "hangup" });
      check(voice.readyState === 1, "last words cut off");
      await until("end after playout", () => voice.readyState === 3);
    } else if (session === "s-3") {
      voice.emit({ type: "error", message: "Missing voice key", error: { data: { reason: "GROK_KEY_REQUIRED" } } });
      check(!problem.hidden, "missing voice error");
    } else {
      voice.onclose();
      check(problem.hidden, "unexpected error on close");
    }
    check(posts.filter(([p]) => p === "/v1/ended").length === 1, "a rejected socket ended a session");
    check(stream.getTracks().every((track) => track.readyState === "ended") && voice.readyState === 3, "failed call leaked resources");
    return "passed";
  };
  run().then((result) => (window.pcmResult = result), (e) => (window.pcmResult = String(e)));
})();
