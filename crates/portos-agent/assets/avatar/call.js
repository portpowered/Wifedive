  // ---- Voice call ------------------------------------------------------------

  // Mouth thresholds on the remote voice's RMS (0..1), and the hysteresis for
  // telling the worker the droid is audible.
  const HALF_AT = 0.02;
  const OPEN_AT = 0.07;
  const SPEAK_AT = 0.015;
  const SPEAK_ON_MS = 120;
  const SPEAK_OFF_MS = 600;
  const SPEAKING_AGAIN_MS = 30000;
  // A pause in the voice, for telling when a reply's voice starts.
  const VOICE_PAUSE_MS = 120;

  let call = null; // the one call, from its first step to teardown
  let refused = null; // a session whose call failed: no retry for it
  let pcmVoice = false; // the worker takes PCM instead of a WebRTC offer
  let camera = false; // the `camera` setting, from the worker's frame
  let cameraStills = false; // also frames on the data channel (Realtime API)

  // A camera frame for the model: at most this often, this large, as JPEG
  // of this quality; smaller and lower only to fit the data channel.
  const FRAME_EVERY_MS = 3000;
  const FRAME_MAX_SIDE = 640;
  const FRAME_MIN_SIDE = 160;
  const FRAME_QUALITIES = [0.7, 0.55, 0.4];
  // The largest data-channel message when the answer names none (RFC 8841).
  const DEFAULT_MESSAGE_MAX = 65536;
  const KEEP_FRAMES = 2;
  const FRAME_LABEL = "Camera view, for context only; not a request.";
  // A picture for the `camera` tool: the worker's cap (MAX_PICTURE), and how
  // long a camera that has just opened may take to show its first frame.
  const PICTURE_MAX = 65536;
  const LOOK_WAIT_MS = 3000;
  let frameCount = 0; // item ids stay unique across calls
  let replyCount = 0;

  // ---- Subtitles ---------------------------------------------------------------

  // The strip's type: as large as fits two rows, down to the smallest, past
  // which the strip grows. No word is ever clipped. The smallest is the type
  // scale's title (/type.css), the largest 1.5 times it: 20 and 30 px.
  // The subtitle's type: 1.5 times the title's size down to the title's,
  // and down to the body's only while the line would not fit the window
  // otherwise (beside the call button in a narrow window).
  function subtitleSizes() {
    const root = getComputedStyle(document.documentElement);
    const title = parseFloat(root.getPropertyValue("--type-title-size"));
    const body = parseFloat(root.getPropertyValue("--type-body-size"));
    const min = title > 0 ? title : 20;
    return [Math.round(min * 1.5), min, body > 0 ? Math.min(body, min) : 14];
  }

  function fitSubtitle() {
    const [largest, smallest, least] = subtitleSizes();
    let size = largest;
    subtitle.style.fontSize = `${size}px`;
    // The strip's height less its 8px top and bottom padding, in rows (a
    // row with readings above it is taller: subtitles.css).
    const lineHeight = subtitle.classList.contains("ruby") ? 1.9 : 1.3;
    const rows = () => (subtitle.clientHeight - 16) / (size * lineHeight);
    while (rows() > 2.2 && size > smallest) {
      size = Math.max(smallest, size - 2);
      subtitle.style.fontSize = `${size}px`;
    }
    // Still over the window's top edge (8px from it): smaller.
    while (subtitle.getBoundingClientRect().top < 8 && size > least) {
      size = Math.max(least, size - 1);
      subtitle.style.fontSize = `${size}px`;
    }
  }

  // A resized window (its grips, resize.js): the type fits the new width.
  window.addEventListener("resize", () => {
    if (subtitle.textContent) fitSubtitle();
  });

  // A Chinese, Japanese or Korean line's readings, from the worker; the
  // line is drawn again when they arrive.
  const readings = window.DroidCaptions.readings(
    (text) =>
      fetch(url("/v1/readings"), { method: "POST", body: text, cache: "no-store" }).then((r) => (r.ok ? r.json() : null)),
    () => renderSubtitle(),
  );

  let subtitleTimer = 0;
  let subtitleText = ""; // the line drawn
  let subtitleLine = null; // and the readings it was drawn with
  function renderSubtitle() {
    clearTimeout(subtitleTimer);
    const view = captions.view();
    const line = view.text ? readings.get(view.text) : null;
    if (subtitleText !== view.text || subtitleLine !== line) {
      subtitleText = view.text;
      subtitleLine = line;
      window.DroidCaptions.renderLine(subtitle, view.text, line);
      if (view.text) fitSubtitle();
    }
    subtitle.classList.toggle("shown", !!view.text);
    if (view.next !== null) subtitleTimer = setTimeout(renderSubtitle, Math.max(0, view.next - performance.now()));
  }

  function iceGathered(pc, ms) {
    if (pc.iceGatheringState === "complete") return Promise.resolve();
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        pc.removeEventListener("icegatheringstatechange", check);
        resolve();
      };
      const check = () => pc.iceGatheringState === "complete" && done();
      const timer = setTimeout(done, ms);
      pc.addEventListener("icegatheringstatechange", check);
    });
  }

  // The microphone, and the camera when the setting is on. A blocked camera
  // leaves the call voice only.
  async function openMedia(c) {
    const audio = { echoCancellation: true, noiseSuppression: true, autoGainControl: true };
    if (c.camera && !c.pcm) {
      try {
        return await navigator.mediaDevices.getUserMedia({
          audio,
          video: { width: { ideal: FRAME_MAX_SIDE }, height: { ideal: 480 }, facingMode: "user" },
        });
      } catch (err) {
        if (err && err.name === "NotAllowedError" && !c.closed) showNotice("Camera blocked");
        c.camera = false;
      }
    }
    try {
      return await navigator.mediaDevices.getUserMedia({ audio });
    } catch (err) {
      // Say what happened: blocked, missing or busy (another app holds it).
      const name = err && err.name ? err.name : String(err);
      console.warn("droid: the microphone did not open:", name);
      const notice = window.DroidCaptions.micNotice(name);
      throw Object.assign(new Error(notice), { mic: notice.toLowerCase() });
    }
  }

  function newCall(session) {
    return {
      session,
      closed: false,
      pcm: pcmVoice,
      camera,
      stills: !pcmVoice && cameraStills,
      mic: null,
      video: null,
      canvas: null,
      lastFrame: -Infinity,
      frames: [], // the ids of the frames still in the conversation
      framing: false, // a frame is being encoded
      reply: null, // the droid's current reply (this page's id)
      pc: null,
      channel: null,
      audio: null,
      raf: 0,
      up: false, // the voice is ready: the user can talk
      speaking: false,
      again: 0, // sends the speaking flag again while it is on
      since: 0,
      events: false, // the channel reports the droid's audio: it, not the level, sets the speaking flag
      hush: false, // cut off: the mouth stays closed until the next reply
      captioned: false, // the channel carries the droid's words
      slow: false, // the worker has not answered the call for SLOW_CALL_MS
      slowTimer: 0,
    };
  }

  function callUp(c) {
    if (c.closed || c.up) return;
    c.up = true;
    earcon("connect");
    renderStatus();
    post("/v1/call-up", "", "text/plain");
    sendCallText();
  }

  function openCamera(c, stream = c.mic) {
    const cam = stream.getVideoTracks()[0];
    if (cam) {
      // Frames are drawn from this element when needed; it is never shown.
      c.video = document.createElement("video");
      c.video.muted = true;
      c.video.playsInline = true;
      c.video.srcObject = new MediaStream([cam]);
      c.video.play().catch(() => undefined);
    }
  }

  function openPeer(c) {
    const pc = new RTCPeerConnection();
    c.pc = pc;
    pc.ontrack = (e) => hear(c, e.streams[0] || new MediaStream([e.track]));
    pc.onconnectionstatechange = () => {
      if (pc.connectionState === "connected") callUp(c);
      if (pc.connectionState === "failed" || pc.connectionState === "closed") {
        if (!c.closed && !c.up) fail("the call's connection failed", c.session, "CALL_FAILED");
        endCall(c, true);
      }
    };
    // Only the voice goes over WebRTC; the camera is sent as still frames.
    for (const track of c.mic.getAudioTracks()) pc.addTrack(track, c.mic);
    c.channel = pc.createDataChannel("oai-events");
    c.channel.onmessage = (e) => realtimeEvent(c, e.data);
    c.channel.onopen = () => sendCallText();
    return pc;
  }

  async function startCall(session) {
    const c = newCall(session);
    call = c;
    captions.reset();
    renderSubtitle();
    try {
      c.mic = await openMedia(c);
      // The worker ended the session while the user was asked for the mic.
      if (c.closed) return c.mic.getTracks().forEach((t) => t.stop());
      if (c.camera) openCamera(c);
      if (c.pcm) {
        await openPcm(c);
        return;
      }
      const pc = openPeer(c);
      // GPT-Live's rules, for the gestures and the camera, come with the
      // call's start (the worker's `thread/realtime/start`), not from here.
      await pc.setLocalDescription(await pc.createOffer());
      await iceGathered(pc, 2000);
      if (c.closed) return;
      c.slowTimer = setTimeout(() => {
        c.slow = !c.closed;
        renderStatus();
      }, SLOW_CALL_MS);
      const res = await fetch(url("/v1/call"), {
        method: "POST",
        headers: { "Content-Type": "application/sdp" },
        body: pc.localDescription.sdp,
        cache: "no-store",
      });
      const text = await res.text();
      clearTimeout(c.slowTimer);
      if (!res.ok) {
        const err = new Error(`call ${res.status}: ${text}`);
        err.why = text || `the droid answered ${res.status}`;
        throw err;
      }
      if (c.closed) return;
      await pc.setRemoteDescription({ type: "answer", sdp: text });
    } catch (err) {
      console.warn("droid: call failed:", err);
      if (!c.closed) {
        refused = session;
        fail(callFailure(err), session, callCode(err));
      }
      endCall(c, !c.pcm || !c.channel);
    }
  }

  // Why a call did not start, in a few words.
  function callFailure(err) {
    if (err && err.why) return err.why;
    if (err && err.mic) return err.mic;
    if (err instanceof TypeError) return "the droid didn't answer";
    return err && err.message ? err.message : String(err);
  }

  // The code of why a call did not start (errors.js).
  function callCode(err) {
    if (err && err.why) return "CALL_FAILED";
    if (err && err.mic) return "MICROPHONE_UNAVAILABLE";
    if (err instanceof TypeError) return "DROID_UNREACHABLE";
    return "CALL_FAILED";
  }

  // Close a call. `report` tells the worker the call ended on our side
  // ("hang-up": the user pressed End call, so the session ends too); a call
  // the worker ended (idle, no session) is closed silently.
  function endCall(c, report) {
    if (!c || c.closed) return;
    c.closed = true;
    if (call === c) call = null;
    clearTimeout(c.slowTimer);
    cancelAnimationFrame(c.raf);
    clearInterval(c.again);
    c.closePcm?.();
    try {
      c.snapshot?.getTracks().forEach((t) => t.stop());
      c.mic?.getTracks().forEach((t) => t.stop());
      c.pc?.close();
      c.audio?.close();
    } catch {
      /* teardown is best effort */
    }
    if (c.video) c.video.srcObject = null;
    if (c.canvas) c.canvas.width = c.canvas.height = 0;
    c.video = c.canvas = null;
    voice.srcObject = null;
    setMouth(undefined, 0);
    captions.ended();
    renderSubtitle();
    renderCaption();
    renderStatus();
    if (report) post("/v1/ended", c.pcm ? c.session : report === "hang-up" ? report : "", "text/plain");
  }

  // Whether the droid is audible, to the worker (its "speaking" state).
  // While it is, the flag is sent again every SPEAKING_AGAIN_MS: the worker
  // gives up on a voice it has had no news of for two minutes (a page that
  // went away), and a long reply is still news.
  function setSpeaking(c, on) {
    if (c.speaking === on) return;
    c.speaking = on;
    c.since = 0;
    clearInterval(c.again);
    if (on) duckChime();
    if (on) c.again = setInterval(() => postSpeaking(true), SPEAKING_AGAIN_MS);
    postSpeaking(on);
    // A text waiting for the droid to finish its reply goes now.
    if (!on) sendCallText();
  }

  // The speaking flag goes to the worker one post at a time, in order. Each
  // post has its own connection, so two sent at once (a reply of one word:
  // on, then off a millisecond later) could reach the worker the other way
  // round, and it would think the droid still talks until the flag went
  // stale. A flag set while a post is out is sent once it is answered; only
  // the last such flag matters.
  let speakingOut = false;
  let speakingNext = null;
  function postSpeaking(on) {
    if (speakingOut) {
      speakingNext = on;
      return;
    }
    speakingOut = true;
    post("/v1/speaking", on ? "1" : "0", "text/plain").then(() => {
      speakingOut = false;
      const next = speakingNext;
      speakingNext = null;
      if (next !== null) postSpeaking(next);
    });
  }

  // The server cut the droid off because the user talked over it (it
  // cancels the reply and clears its audio itself; no `response.cancel`
  // from here). The mouth closes, the cut reply's later lines never show,
  // and the worker hears the voice stop.
  function bargeIn(c, id) {
    captions.cut(id);
    // Until the next reply starts (only known when the channel reports the
    // droid's audio; otherwise the level closes the mouth as the voice stops).
    c.hush = c.events;
    setMouth("closed", 0);
    setSpeaking(c, false);
  }

  // One server event from the `oai-events` channel. Both the current and the
  // older (`response.audio_transcript.*`) names of the transcript events.
  function realtimeEvent(c, data) {
    if (c.closed || typeof data !== "string") return;
    let e;
    try {
      e = JSON.parse(data);
    } catch {
      return;
    }
    switch (e && e.type) {
      case "response.output_audio_transcript.delta":
      case "response.audio_transcript.delta":
        c.captioned = true;
        captions.delta(e.response_id || e.item_id, e.delta);
        break;
      case "response.output_audio_transcript.done":
      case "response.audio_transcript.done":
        c.captioned = true;
        captions.done(e.response_id || e.item_id, e.transcript);
        break;
      case "output_audio_buffer.started":
        c.events = true;
        c.hush = false;
        captions.started(e.response_id);
        setSpeaking(c, true);
        break;
      case "output_audio_buffer.stopped":
        c.events = true;
        captions.stopped(e.response_id);
        setSpeaking(c, false);
        break;
      // The server cut the reply off: it cleared the droid's audio, or
      // cancelled the response. Either may come; the second does nothing.
      case "output_audio_buffer.cleared":
        c.events = true;
        bargeIn(c, e.response_id);
        break;
      case "response.done":
        if (e.response && e.response.status === "cancelled") bargeIn(c, e.response.id);
        break;
      // The user started speaking. That alone cuts nothing: the server may
      // not cancel (a cough, `interrupt_response` off), and then the droid
      // talks on. Only with no audio events on the channel does the voice
      // level stand in for them.
      case "input_audio_buffer.speech_started":
        if (!c.events && c.speaking) bargeIn(c);
        sendFrame(c);
        break;
      // GPT-Live (`voice = "live"`, realtime v3): the droid's words arrive
      // as they are said, each piece its own item, and turns, not audio
      // buffers, mark who talks. A reply runs from its first piece (which
      // comes before its `turn.created`) to the assistant's `turn.done`,
      // which also ends a reply the user cut off: its words stop with its
      // voice. GPT-Live sends no barge-in event and takes no images.
      case "output_transcript.added":
        c.events = true;
        c.captioned = true;
        if (!c.reply) c.reply = `live_${++replyCount}`;
        captions.spoken(c.reply, e.item && e.item.text);
        setSpeaking(c, true);
        break;
      case "turn.done":
        if (e.turn && e.turn.role === "assistant" && c.reply) {
          captions.done(c.reply, e.turn.transcript);
          c.reply = null;
          setSpeaking(c, false);
        }
        break;
      default:
        return;
    }
    renderSubtitle();
    renderCaption();
  }

  // Shows the model what the camera sees now, as a user image item labelled
  // as context (as Echo does). At most one every FRAME_EVERY_MS; only the
  // newest KEEP_FRAMES stay in the conversation, because the model reads
  // (and bills) every image in it again at each reply. The frame is sent,
  // never kept here. One message must fit the data channel's largest
  // (`maxMessageSize`, 64 KiB when the answer names none), so a frame that
  // does not steps its quality down, then its size. The JPEG is encoded off
  // the page's thread (`toBlob`), so the call's events (a barge-in) are not
  // held up while it is made.
  async function sendFrame(c) {
    const v = c.video;
    if (!c.stills || c.framing || !hasVideoFrame(v) || !c.channel || c.channel.readyState !== "open") return;
    const now = performance.now();
    if (now - c.lastFrame < FRAME_EVERY_MS) return;
    c.lastFrame = now;
    c.framing = true;
    try {
      const largest = c.pc && c.pc.sctp && c.pc.sctp.maxMessageSize;
      const limit = Number.isFinite(largest) && largest > 0 ? largest : DEFAULT_MESSAGE_MAX;
      const id = `droid_cam_${++frameCount}`;
      // The message less its image: the envelope and the data URL's prefix.
      const envelope = frameItem(id, "").length + JPEG_URL.length;
      c.canvas = c.canvas || document.createElement("canvas");
      // Start from the size that fitted last time: the camera's picture
      // changes little, and each try is an encode. Bytes, as the channel
      // counts them (the JSON is ASCII; base64 is 4/3).
      const fit = await encode(c, c.canvas, c.frameSide || FRAME_MAX_SIDE, (blob, side) => {
        const fits = envelope + 4 * Math.ceil(blob.size / 3) <= limit;
        if (fits) c.frameSide = side;
        return fits;
      });
      if (c.closed) return;
      if (!fit) {
        console.warn("droid: no camera frame fits the data channel");
        return;
      }
      const message = frameItem(id, await dataUrl(fit));
      if (c.closed || c.channel.readyState !== "open") return;
      c.channel.send(message);
      c.frames.push(id);
      while (c.frames.length > KEEP_FRAMES) {
        c.channel.send(JSON.stringify({ type: "conversation.item.delete", item_id: c.frames.shift() }));
      }
    } catch (err) {
      console.warn("droid: no camera frame:", err);
    } finally {
      c.framing = false;
    }
  }

  // The call's camera picture as a JPEG that `fits`: from `start` pixels on
  // its long side, each quality in turn, then smaller. Null when none fits
  // or the call closed.
  async function encode(c, canvas, start, fits) {
    const v = c.video;
    let side = Math.min(start, Math.max(v.videoWidth, v.videoHeight));
    while (side >= FRAME_MIN_SIDE) {
      if (c.closed || !c.video) return null;
      const scale = side / Math.max(v.videoWidth, v.videoHeight);
      canvas.width = Math.max(1, Math.round(v.videoWidth * scale));
      canvas.height = Math.max(1, Math.round(v.videoHeight * scale));
      canvas.getContext("2d").drawImage(v, 0, 0, canvas.width, canvas.height);
      for (const quality of FRAME_QUALITIES) {
        const blob = await jpeg(canvas, quality);
        if (c.closed) return null;
        if (blob && fits(blob, side)) return blob;
      }
      side = Math.floor(side * 0.75);
    }
    return null;
  }

  // A resize can report the track's dimensions before there are pixels to draw.
  function hasVideoFrame(v) {
    return v && v.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA && v.videoWidth > 0 && v.videoHeight > 0;
  }

  // Waits until the camera has shown a frame, for at most `ms`.
  function videoReady(v, ms) {
    if (hasVideoFrame(v)) return Promise.resolve();
    return new Promise((resolve) => {
      const done = () => {
        clearTimeout(timer);
        v.removeEventListener("loadeddata", check);
        v.removeEventListener("resize", check);
        v.removeEventListener("playing", check);
        resolve();
      };
      const check = () => {
        if (hasVideoFrame(v)) done();
      };
      const timer = setTimeout(done, ms);
      v.addEventListener("loadeddata", check);
      v.addEventListener("resize", check);
      v.addEventListener("playing", check);
    });
  }

  // The `camera` tool's request `id` (a `look` event): what the call's camera
  // sees now, as a JPEG within the worker's cap, or "none" when no camera is
  // open (no call, the setting off, or the camera blocked or missing). The
  // picture is sent and dropped, never kept or logged.
  async function look(id) {
    if (!Number.isSafeInteger(id) || id < 0) return;
    const c = call;
    let picture = null;
    // A PCM session only needs the microphone. An explicitly permitted
    // snapshot opens a separate camera track for this one tool request.
    const snapshot = c?.pcm && c.camera && c.up;
    if (c && !c.closed && !c.looking && (c.video || snapshot)) {
      c.looking = true;
      const canvas = document.createElement("canvas");
      const deadline = performance.now() + LOOK_WAIT_MS;
      try {
        if (snapshot) {
          c.snapshot = await navigator.mediaDevices.getUserMedia({
            audio: false,
            video: { width: { ideal: FRAME_MAX_SIDE }, height: { ideal: 480 }, facingMode: "user" },
          });
          if (!c.closed && performance.now() < deadline) openCamera(c, c.snapshot);
        }
        if (c.video) await videoReady(c.video, Math.max(0, deadline - performance.now()));
        if (!c.closed && hasVideoFrame(c.video) && performance.now() < deadline) {
          picture = await encode(c, canvas, FRAME_MAX_SIDE, (blob) => blob.size <= PICTURE_MAX);
        }
      } catch (err) {
        console.warn("droid: no camera picture:", err);
      } finally {
        if (snapshot) {
          c.snapshot?.getTracks().forEach((t) => t.stop());
          if (c.video) c.video.srcObject = null;
          c.video = c.snapshot = null;
        }
        c.looking = false;
        canvas.width = canvas.height = 0;
      }
    }
    if (picture && !c.closed) post(`/v1/look/${id}`, picture, "image/jpeg");
    else post(`/v1/look/${id}/none`);
  }

  const JPEG_URL = "data:image/jpeg;base64,";

  function jpeg(canvas, quality) {
    return new Promise((resolve) => canvas.toBlob(resolve, "image/jpeg", quality));
  }

  function dataUrl(blob) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result));
      reader.onerror = () => reject(reader.error);
      reader.readAsDataURL(blob);
    });
  }

  // The user item that shows the model one frame.
  function frameItem(id, image) {
    return JSON.stringify({
      type: "conversation.item.create",
      item: {
        id,
        type: "message",
        role: "user",
        content: [
          { type: "input_text", text: FRAME_LABEL },
          { type: "input_image", image_url: image },
        ],
      },
    });
  }

  // Play the droid's voice and drive the mouth and the speaking flag from it.
  function hear(c, stream) {
    if (c.closed || c.audio) return;
    voice.srcObject = stream;
    voice.play().catch(() => undefined);
    try {
      const Ctx = window.AudioContext || window.webkitAudioContext;
      const audio = new Ctx();
      c.audio = audio;
      audio.resume().catch(() => undefined);
      const analyser = audio.createAnalyser();
      analyser.fftSize = 1024;
      // Not connected to the destination: the <audio> element plays it.
      audio.createMediaStreamSource(stream).connect(analyser);
      watchVoice(c, analyser);
    } catch (err) {
      console.warn("droid: no voice analyser:", err);
    }
  }

  function watchVoice(c, analyser) {
    const data = new Float32Array(analyser.fftSize);
    let smooth = 0;
    let quietSince = -Infinity; // the voice has been inaudible since then
    const frame = (now) => {
      if (c.closed) return;
      c.raf = requestAnimationFrame(frame);
      analyser.getFloatTimeDomainData(data);
      let sum = 0;
      for (let i = 0; i < data.length; i++) sum += data[i] * data[i];
      const rms = Math.sqrt(sum / data.length);
      // Fast attack, slower release, so the mouth does not flutter.
      smooth = rms > smooth ? rms : smooth * 0.8 + rms * 0.2;
      const next = c.hush || smooth < HALF_AT ? "closed" : smooth < OPEN_AT ? "half" : "open";
      setMouth(next, c.hush ? 0 : Math.min(1, smooth / (OPEN_AT * 2)));
      speaking(c, rms >= SPEAK_AT, now);
      // The voice audible after a pause: on GPT-Live, whose words run
      // ahead of its voice, a sentence or clause is heard from now.
      if (rms < SPEAK_AT) {
        if (quietSince === null) quietSince = now;
      } else {
        if (quietSince !== null && now - quietSince >= VOICE_PAUSE_MS) {
          captions.audible();
          renderSubtitle();
        }
        quietSince = null;
      }
    };
    c.raf = requestAnimationFrame(frame);
  }

  // Hysteresis: on after SPEAK_ON_MS above the threshold, off after
  // SPEAK_OFF_MS below it. Only while the channel has not reported the
  // droid's audio itself (`output_audio_buffer.*`), which is exact.
  function speaking(c, loud, now) {
    if (c.events) return;
    if (loud === c.speaking) {
      c.since = 0;
      return;
    }
    if (!c.since) c.since = now;
    if (now - c.since < (loud ? SPEAK_ON_MS : SPEAK_OFF_MS)) return;
    setSpeaking(c, loud);
  }
