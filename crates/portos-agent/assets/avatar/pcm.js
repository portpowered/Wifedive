  // Worker voice transport. Only the local worker knows the provider and
  // credentials. Each binary message is mono 16 kHz little-endian PCM16.
  const PCM_RATE = 16000;
  const MAX_BUFFERED_BYTES = PCM_RATE * 2 / 4; // 250 ms of microphone audio
  const MAX_PLAYBACK_S = 30;
  const PCM_READY_MS = 35000; // Local worker, key lookup, socket and session setup.

  // Runs on the audio thread. Keep the context at the device's native rate
  // (including 44.1 kHz on some Macs) and average the part of each input
  // sample that falls in an output sample, carrying fractions between blocks.
  // A small pool of 20 ms packets bounds the queue if the page falls behind.
  function pcmWorklet(rate) {
    class Recorder extends AudioWorkletProcessor {
      constructor() {
        super();
        this.pool = Array.from({ length: 8 }, () => new DataView(new ArrayBuffer(rate * 2 / 50)));
        // The last packet may be half full. Return empties to the other end.
        this.port.onmessage = ({ data }) => this.pool.unshift(new DataView(data));
        this.at = this.sum = this.used = 0;
      }

      process(inputs) {
        const samples = inputs[0][0];
        if (!samples) return true;
        for (let i = 0; i < samples.length; i++) {
          let left = rate;
          while (left > 0) {
            const weight = Math.min(left, sampleRate - this.used);
            this.sum += samples[i] * weight;
            this.used += weight;
            left -= weight;
            if (this.used < sampleRate) continue;
            const packet = this.pool[this.pool.length - 1];
            if (packet) {
              packet.setInt16(this.at, Math.max(-32768, Math.min(32767, Math.round(this.sum * 32768 / sampleRate))), true);
              this.at += 2;
              if (this.at === packet.byteLength) {
                this.pool.pop();
                this.port.postMessage(packet.buffer, [packet.buffer]);
                this.at = 0;
              }
            }
            this.used = this.sum = 0;
          }
        }
        return true;
      }
    }
    registerProcessor("droid-mic", Recorder);
  }

  async function openPcm(c) {
    const Ctx = window.AudioContext || window.webkitAudioContext;
    const audio = c.audio = new Ctx();
    const scheduled = new Map();
    let hangingUp = false;
    let next = 0;
    let item = null;

    function finish(why, code = "CALL_FAILED") {
      if (c.closed) return;
      refused = c.session;
      if (why) fail(why, c.session, code);
      // The worker owns the accepted socket. A rejected second window must
      // never end the session that is still live in the first one.
      endCall(c, !c.channel);
    }

    c.slowTimer = setTimeout(() => finish("The voice service didn't answer"), PCM_READY_MS);
    await audio.resume();
    if (c.closed) return;
    const module = URL.createObjectURL(new Blob(["(", pcmWorklet.toString(), ")(", PCM_RATE, ")"], { type: "text/javascript" }));
    try {
      await audio.audioWorklet.addModule(module);
    } finally {
      URL.revokeObjectURL(module);
    }
    if (c.closed) return;
    const recorder = new AudioWorkletNode(audio, "droid-mic", { channelCount: 1, channelCountMode: "explicit" });
    const microphone = audio.createMediaStreamSource(c.mic);
    const analyser = audio.createAnalyser();
    analyser.fftSize = 1024;
    analyser.connect(audio.destination);
    watchVoice(c, analyser);
    c.events = true;

    const endpoint = new URL(url("/v1/voice"), location.href);
    endpoint.protocol = endpoint.protocol === "https:" ? "wss:" : "ws:";
    endpoint.searchParams.set("session", c.session);
    const socket = c.channel = new WebSocket(endpoint.href);
    socket.binaryType = "arraybuffer";
    c.closePcm = () => {
      microphone.disconnect();
      recorder.port.close();
      recorder.disconnect();
      socket.close();
      clear(false);
    };
    recorder.port.onmessage = ({ data }) => {
      if (c.closed) return;
      if (c.up && !c.reconnecting && socket.readyState === WebSocket.OPEN && socket.bufferedAmount < MAX_BUFFERED_BYTES) socket.send(data);
      recorder.port.postMessage(data, [data]);
    };
    recorder.onprocessorerror = () => finish("The microphone stopped working");

    function play(data) {
      const samples = new DataView(data);
      const count = data.byteLength / 2;
      const now = audio.currentTime;
      if (!Number.isInteger(count) || !count) return finish("Invalid voice audio");
      if (Math.max(0, next - now) + count / PCM_RATE > MAX_PLAYBACK_S || scheduled.size >= 4096) return finish("Voice playback fell behind");
      const source = audio.createBufferSource();
      source.buffer = audio.createBuffer(1, count, PCM_RATE);
      const out = source.buffer.getChannelData(0);
      for (let i = 0; i < count; i++) out[i] = samples.getInt16(i * 2, true) / 32768;
      source.connect(analyser);
      // A small lead absorbs jitter at the beginning of each burst.
      const start = next > now ? next : now + 0.04;
      const part = { item, start, duration: source.buffer.duration };
      scheduled.set(source, part);
      source.onended = () => {
        if (!scheduled.delete(source) || c.closed) return;
        if (part.item) part.item.played += part.duration;
        if (!scheduled.size) {
          setSpeaking(c, false);
          if (hangingUp) finish();
        }
      };
      source.start(start);
      next = start + part.duration;
      c.hush = false;
      setSpeaking(c, true);
    }

    // The worker can trim the conversation to what was actually heard.
    // Count completed buffers and only the played part of the current one.
    function clear(report) {
      const now = audio.currentTime;
      const cut = new Set();
      for (const [source, part] of scheduled) {
        source.onended = null;
        source.stop();
        if (part.item) {
          const elapsed = Math.max(0, now - part.start);
          part.item.played += Math.min(part.duration, elapsed);
          if (elapsed < part.duration) cut.add(part.item);
        }
      }
      scheduled.clear();
      next = 0;
      item = null;
      if (report && socket.readyState === WebSocket.OPEN) {
        for (const { id, played } of cut) socket.send(JSON.stringify({ type: "truncate", item: id, played_ms: Math.floor(played * 1000) }));
      }
    }

    socket.onclose = () => finish();
    socket.onmessage = ({ data }) => {
      if (c.closed) return;
      try {
        if (data instanceof ArrayBuffer) return c.up && play(data);
        const event = JSON.parse(data);
        if (event.type === "error") return finish(event.message || "The voice call failed", event.error?.data?.reason);
        if (event.type === "preparing" && !c.up && !c.preparing) {
          // Only the local worker can extend startup for account renewal.
          // Allow the advertised bound once, plus five seconds for local IPC.
          if (!Number.isSafeInteger(event.ready_ms) || event.ready_ms <= 0 || event.ready_ms > 180000) return;
          c.preparing = true;
          clearTimeout(c.slowTimer);
          c.slowTimer = setTimeout(() => finish("The voice service didn't answer", "CALL_TIMEOUT"), event.ready_ms + 5000);
        } else if (event.type === "reconnecting" && !hangingUp) {
          c.reconnecting = event.active;
          if (c.reconnecting) microphone.disconnect();
          else microphone.connect(recorder);
          renderStatus();
        } else if (event.type === "hangup") {
          hangingUp = true;
          microphone.disconnect();
          if (!scheduled.size) return finish();
          c.slowTimer = setTimeout(() => finish(), (MAX_PLAYBACK_S + 1) * 1000);
        } else if (event.type === "ready" && !c.up) {
          clearTimeout(c.slowTimer);
          c.preparing = false;
          microphone.connect(recorder);
          recorder.connect(audio.destination); // the worklet's output is silent
          callUp(c);
        } else if (event.type === "item") {
          if (event.id !== item?.id) item = event.id ? { id: event.id, played: 0 } : null;
        } else if (event.type === "clear") {
          clear(true);
          if (hangingUp) return finish();
          bargeIn(c, c.reply);
          c.reply = null;
        } else if (event.type === "transcript" || event.type === "transcript_done") {
          c.captioned = true;
          if (!c.reply) {
            c.reply = "pcm_" + ++replyCount;
            captions.started(c.reply);
          }
          if (event.type === "transcript") captions.delta(c.reply, event.delta);
          else {
            captions.done(c.reply, event.text);
            c.reply = null;
          }
        } else return;
        renderSubtitle();
        renderCaption();
      } catch {
        finish("The voice stream couldn't be played");
      }
    };
  }
