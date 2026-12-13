// The droid's subtitles: what it says, cut into short lines and shown in
// time with its voice, as Echo's caption strip does (Echo's design
// "Captions of the agent's speech", section 1.2). Plain ES2020, no build
// step, no DOM: events in, the line to show out. The clock is injected, so
// tests drive it.
//
// - Only the droid's words. The user's are never shown.
// - Cut at sentence ends, then at clause marks, words and characters, so a
//   line is at most two rows of 42 characters. Nothing is left out.
// - A line shows when its words are heard: its reply's audio start plus the
//   time its earlier words take to say. It stays at least its reading time,
//   chars / 17 s, from 0.833 to 7 s. The next line replaces it whole.
// - GPT-Live's words arrive as they are said, a word or two at a time,
//   0.1 to 1 s before the voice says them (more as the reply goes on). A
//   new line starts at a sentence, at a clause mark past 24 characters, or
//   where the next word would not fit. A line that starts a sentence or
//   clause shows when the voice is audible again after the pause before it
//   (`audible`), or a second after its words if no pause is heard. Then it
//   grows word by word, each word its arrival plus the lead just measured;
//   before any is, the last reply's, at first 250 ms. The line before it
//   then stays 0.833 s at least, not its reading time: it was on screen
//   while it was said.
// - The last line stays until the droid talks again. When the call ends,
//   lines due within 2.5 s still show, then the strip empties.
// - A barge-in cuts the reply that was playing: its later lines, and any of
//   its words that still arrive, never show. What is on screen stays.
//
// - Readings over Chinese, Japanese and Korean words, as ruby above the
//   line (renderLine): furigana over kanji, pinyin over hanzi, romanization
//   over hangul. The worker finds them (POST /v1/readings, its compiled-in
//   dictionaries); `readings` keeps the last few lines' and asks for a new
//   one's. A line shows at once, bare or with the readings of the line it
//   grew from, and gets its own when they come. Latin text never asks.
//
// Also the bubble's notice for a microphone that does not open (micNotice).
"use strict";
(function (root) {
  const ROW_CHARS = 42;
  const LINE_CHARS = 2 * ROW_CHARS;
  const READ_CPS = 17;
  const MIN_HOLD_MS = 833;
  const MAX_HOLD_MS = 7000;
  // How long a character takes to say, for placing a line within its
  // reply's audio (Echo's default for Latin script).
  const SAY_MS_PER_CHAR = 67;
  const LINGER_MS = 2500;
  // GPT-Live: the lead of its words over its voice until one is measured,
  // and the most a measured one can be.
  const LEAD_MS = 250;
  const MAX_LEAD_MS = 1000;
  // Replies kept at once; older ones are over.
  const MAX_REPLIES = 8;

  const length = (text) => Array.from(text).length;

  // How long a line stays at least: its reading time.
  function hold(text) {
    return Math.min(MAX_HOLD_MS, Math.max(MIN_HOLD_MS, (length(text) / READ_CPS) * 1000));
  }

  // A sentence ends at . ! ? or an ellipsis followed by a space (with any
  // closing quote or bracket), at CJK full stops, or at a line break.
  const SENTENCE_END = /[.!?…]+["'”’)\]]*(?=\s)|[。！？]+["'”’」』)\]]*|\n/g;

  // Splits `text` into whole sentences and the unfinished rest. With
  // `final`, the rest is a sentence too.
  function sentences(text, final) {
    const out = [];
    let start = 0;
    SENTENCE_END.lastIndex = 0;
    let m;
    while ((m = SENTENCE_END.exec(text)) !== null) {
      const end = m.index + m[0].length;
      out.push(text.slice(start, end));
      start = end;
    }
    let rest = text.slice(start);
    if (final) {
      out.push(rest);
      rest = "";
    }
    return { done: out.map((s) => s.replace(/\s+/g, " ").trim()).filter(Boolean), rest };
  }

  // Where to cut `chars` (an array of characters, longer than a line): the
  // last clause mark that fits, else the last space, else a full line.
  function cutAt(chars) {
    let clause = -1;
    let space = -1;
    for (let i = 1; i <= LINE_CHARS && i < chars.length; i++) {
      const c = chars[i - 1];
      if (/[,;:，；：、]/.test(c) && chars[i] === " ") clause = i;
      else if (/[–—]/.test(chars[i]) && c === " ") clause = i;
      else if (/[，；：、]/.test(c)) clause = i;
      if (chars[i] === " ") space = i;
    }
    if (clause > 0) return clause;
    if (space > 0) return space;
    return LINE_CHARS;
  }

  // A clause long enough to be a streamed line of its own.
  const MIN_CLAUSE = 24;
  // Whether the next word of a streamed line (`gap`: with a space between,
  // `br`: a line break) starts a sentence.
  function sentenceEnds(line, gap, br) {
    return br || /[。！？]["'”’」』)\]]*$/.test(line) || (gap && /[.!?…]["'”’)\]]*$/.test(line));
  }

  // Whether a streamed line ends before the next word: after a sentence,
  // or after a clause of MIN_CLAUSE characters.
  function lineEnds(line, gap, br) {
    if (sentenceEnds(line, gap, br)) return true;
    if (length(line) < MIN_CLAUSE) return false;
    return /[，；：、]$/.test(line) || (gap && /[,;:]$/.test(line));
  }

  // One sentence as lines of at most LINE_CHARS characters.
  function chunk(sentence) {
    let chars = Array.from(sentence);
    const out = [];
    while (chars.length > LINE_CHARS) {
      const at = cutAt(chars);
      out.push(chars.slice(0, at).join("").trim());
      chars = chars.slice(at);
      while (chars[0] === " ") chars.shift();
    }
    const last = chars.join("").trim();
    if (last) out.push(last);
    return out.filter(Boolean);
  }

  function create(options) {
    const now = (options && options.now) || (() => performance.now());
    let replies = []; // in the order they began
    let shown = null; // { text, at, r }: r is the reply it came from
    let clearAt = null; // the call ended: when the strip empties
    let due = null; // when the next line is due, if one is waiting
    let endedAt = null; // the call ended: lines due after this never show
    let anon = 0; // replies with no id: a cut, a done or a new start begins the next one
    let lead = LEAD_MS; // GPT-Live: the last measured lead of its words over its voice
    let audibleAt = null; // when the droid's voice last became audible

    function keyOf(id) {
      return id ? String(id) : `anon-${anon}`;
    }

    function find(id) {
      const key = keyOf(id);
      return replies.find((r) => r.key === key);
    }

    function reply(id) {
      let r = find(id);
      if (!r) {
        r = {
          key: keyOf(id),
          received: "",
          rest: "",
          said: 0,
          lines: [],
          next: 0,
          started: null,
          stopped: false,
          cut: false,
          done: false,
          streamed: false,
          lead: null, // streamed: its words' lead over its voice, once heard
          flushed: null, // streamed: its voice ended; what is left shows now
          line: null, // streamed: the line its words go on
          gap: false, // streamed: the next word comes after a space
          br: false, // streamed: ... or a line break
          onScreen: null, // streamed: the start of its line on screen
        };
        replies.push(r);
        if (replies.length > MAX_REPLIES) replies = replies.slice(-MAX_REPLIES);
      }
      return r;
    }

    // A line placed by its earlier words' speaking time after the reply's
    // audio starts.
    function addLine(r, line) {
      r.lines.push({ text: line, offset: r.said, at: null });
      r.said += length(line) + 1;
    }

    // Adds text to a reply and cuts what is whole into lines.
    function take(r, text, final) {
      if (r.cut || r.done) return;
      r.received += text;
      const { done, rest } = sentences(r.rest + text, final);
      r.rest = rest;
      for (const sentence of done) {
        for (const line of chunk(sentence)) addLine(r, line);
      }
      if (final) finish(r);
    }

    function finish(r) {
      r.done = true;
      if (r.key === keyOf(null)) anon += 1;
    }

    // A streamed reply's line as it is now, its words arrived at `t`.
    // `grow`: the line on screen, longer (or a word moved off it); else a
    // new line, which may start after a pause. Words that came together
    // show together; a word moved off a line before it showed never shows
    // there.
    function snap(r, text, grow, t, pause) {
      r.line = text;
      const last = r.lines[r.lines.length - 1];
      // Not shown yet: words that came together, or a word moved off it.
      const waiting = grow && last && last.live && r.lines.length - 1 >= r.next;
      if (waiting && (last.at === t || last.text.startsWith(text))) last.text = text;
      else r.lines.push({ text, at: t, live: true, grow, pause: !grow && !!pause, onset: null });
    }

    // One word (or a piece of one: `gap` false) of a streamed reply.
    function word(r, w, gap, br, t) {
      const line = r.line;
      let head = ""; // a word begun on the full line, moved to the next
      // A line that starts a sentence or clause: the voice may pause before it.
      const pause = line === null || lineEnds(line, gap, br);
      if (!pause) {
        const joined = line + (gap ? " " : "") + w;
        // Room is kept for a mark that may follow a word (a lone "." comes
        // as a piece of its own), so the word need not move on for it.
        const room = /[\p{L}\p{N}]$/u.test(w) ? LINE_CHARS - 1 : LINE_CHARS;
        if (length(joined) <= room) return snap(r, joined, true, t);
        const space = gap ? -1 : line.lastIndexOf(" ");
        if (space > 0) {
          head = line.slice(space + 1);
          snap(r, line.slice(0, space), true, t);
        }
      }
      let chars = Array.from(head + w);
      while (chars.length > LINE_CHARS) {
        snap(r, chars.slice(0, LINE_CHARS).join(""), false, t);
        chars = chars.slice(LINE_CHARS);
      }
      snap(r, chars.join(""), false, t, pause);
    }

    // Words of a streamed reply, heard as they arrive (plus its lead).
    function hear(r, text) {
      if (r.cut || r.done) return;
      r.received += text;
      const t = now();
      for (const token of text.match(/\s+|\S+/g) || []) {
        if (/^\s/.test(token)) {
          r.gap = true;
          if (/\n/.test(token) && r.line !== null) r.br = true;
          continue;
        }
        // A sentence the words run on into with no space ("behind.The"):
        // it starts all the same.
        if (r.line !== null && /[.!?]$/.test(r.line) && /^[A-Z][a-z]/.test(token)) r.gap = true;
        // CJK runs have no spaces: a sentence or clause mark ends a word.
        for (const w of token.split(/(?<=[。！？，；：、]["'”’」』)\]]*)(?=[^"'”’」』)\]])/)) {
          word(r, w, r.gap, !!r.br, t);
          r.gap = false;
          r.br = false;
        }
      }
    }

    // When a reply's line is heard. A streamed line: its words' arrival
    // plus the lead. A line that starts a sentence or clause, while the
    // words run ahead: when the voice is audible again after the pause
    // before it (once the voice was heard at all), or MAX_LEAD_MS after its
    // words (a pause too short to hear). The lead grows within a reply (0.1
    // to 1 s on a real call): the pause is the surer sign. Shown by the
    // lead and 250 ms more instead, such a line was up to 0.4 s early on
    // recorded calls.
    function heardAt(r, line) {
      if (!line.live) return line.at !== null ? line.at : r.started + line.offset * SAY_MS_PER_CHAR;
      const ahead = r.lead !== null ? r.lead : lead;
      let at = line.at + ahead;
      if (line.pause && audibleAt !== null && ahead > 0) {
        at = line.onset !== null ? line.onset : line.at + MAX_LEAD_MS;
      }
      return r.flushed !== null ? Math.min(at, r.flushed) : at;
    }

    // Shows every line that is due by `t`. After the call ended, lines due
    // within the linger still show, each for its reading time.
    function advance(t) {
      due = null;
      if (clearAt !== null && t >= clearAt) {
        shown = null;
        clearAt = null;
        endedAt = null;
        replies = [];
        return;
      }
      for (;;) {
        const r = replies.find((x) => !x.cut && x.next < x.lines.length);
        if (!r || r.started === null) return;
        const line = r.lines[r.next];
        let at = heardAt(r, line);
        // A line stays its reading time before the next replaces it, unless
        // its reply was cut: the voice that follows is already speaking. A
        // streamed line grows as its words are heard, and the line before
        // it stays the least time only: it was on screen while it was said,
        // and GPT-Live says up to 21 characters a second (with the reading
        // time, lines were up to 0.75 s late on real calls).
        if (shown && !shown.r.cut && !line.grow) at = Math.max(at, shown.at + (line.live ? MIN_HOLD_MS : hold(shown.text)));
        if (endedAt !== null && at > endedAt) {
          replies = [];
          return;
        }
        if (at > t) {
          due = at;
          return;
        }
        // Shown now: a line whose time passed (its words came late) still
        // stays its whole reading time, counted from its first words.
        shown = { text: line.text, at: line.grow && shown ? shown.at : t, r };
        if (line.live && !line.grow) {
          r.onScreen = line;
          line.shown = t;
        }
        if (clearAt !== null) clearAt = Math.max(clearAt, t + hold(line.text));
        r.next += 1;
      }
    }

    function cut(r) {
      if (!r || r.cut) return;
      r.cut = true;
      r.next = r.lines.length;
      r.rest = "";
      if (r.key === keyOf(null)) anon += 1;
    }

    // The reply whose audio is playing: the newest that started and did not stop.
    function playing() {
      for (let i = replies.length - 1; i >= 0; i--) {
        const r = replies[i];
        if (r.started !== null && !r.stopped && !r.cut) return r;
      }
      return null;
    }

    // A reply's audio is heard from now.
    function start(id) {
      const t = now();
      clearAt = null;
      endedAt = null;
      const r = id ? reply(id) : replies.find((x) => x.started === null && !x.cut) || reply(null);
      if (r.started === null) r.started = t;
      // Replies before it that never started were never heard: drop them.
      replies = replies.filter((x) => x === r || x.started !== null || replies.indexOf(x) > replies.indexOf(r));
      return r;
    }

    return {
      // An assistant transcript delta (`response.output_audio_transcript.delta`).
      delta(id, text) {
        if (typeof text === "string" && text) take(reply(id), text, false);
      },
      // A piece of a reply whose words arrive as they are said (GPT-Live's
      // `output_transcript.added`): the reply is heard from its first piece.
      spoken(id, text) {
        if (typeof text !== "string" || !text) return;
        const known = find(id);
        if (known && (known.cut || known.done)) return;
        const r = start(id);
        const fresh = !r.streamed;
        r.streamed = true;
        hear(r, text);
        // Its voice was heard first: its words come late, and show as they come.
        if (fresh && audibleAt !== null && r.started - audibleAt <= MAX_LEAD_MS && r.lines.length) {
          r.lead = 0;
          r.lines[0].onset = r.started;
        }
      },
      // The droid's voice became audible after a pause: the sentence or
      // clause of the newest streamed reply that is next to show (or that
      // showed within 250 ms, by its lead), its words arrived within
      // MAX_LEAD_MS, is heard from now. That measures the lead.
      audible() {
        const t = now();
        advance(t);
        audibleAt = t;
        for (let i = replies.length - 1; i >= 0; i--) {
          const r = replies[i];
          if (!r.streamed || r.cut || r.started === null) continue;
          let line = r.lines[r.next];
          // Shown by its lead just before: the voice came a little later.
          if (!line || !line.pause) line = r.onScreen && t - r.onScreen.shown <= LEAD_MS ? r.onScreen : null;
          if (line && line.pause && line.onset === null && t - line.at <= MAX_LEAD_MS) {
            line.onset = t;
            r.lead = t - line.at;
            lead = r.lead;
          }
          return;
        }
      },
      // The reply's whole transcript (`...transcript.done`): finishes its
      // last sentence. A streamed reply's voice has ended: its words still
      // waiting show now.
      done(id, text) {
        const r = reply(id);
        if (r.cut || r.done) return;
        const whole = typeof text === "string" ? text : "";
        // The deltas may have missed some: the whole text wins where it extends them.
        const more = whole.startsWith(r.received) ? whole.slice(r.received.length) : r.received ? "" : whole;
        if (r.streamed) {
          hear(r, more);
          r.flushed = now();
          finish(r);
        } else take(r, more, true);
      },
      // `output_audio_buffer.started`: this reply's audio is heard from now.
      started(id) {
        // With no id, a start after the current reply's own start is the
        // next reply's (unless one is already waiting to be heard).
        if (!id) {
          const current = find(null);
          const waiting = replies.some((x) => x.started === null && !x.cut);
          if (current && current.started !== null && !waiting) anon += 1;
        }
        start(id);
      },
      // `output_audio_buffer.stopped`: its audio finished; its lines still show.
      stopped(id) {
        const r = id ? find(id) : playing();
        if (r) r.stopped = true;
      },
      // A barge-in: the reply that was playing (or `id`) is cut.
      cut(id) {
        // Lines already due were heard: they show (and stay) first.
        advance(now());
        cut(id ? find(id) : playing());
      },
      // The call ended: lines already heard and due within the linger still
      // show; then the strip empties.
      ended() {
        const t = now();
        advance(t);
        endedAt = t + LINGER_MS;
        clearAt = endedAt;
        if (shown) clearAt = Math.max(clearAt, shown.at + hold(shown.text));
      },
      // Empty at once, and forget every reply.
      reset() {
        replies = [];
        shown = null;
        clearAt = null;
        endedAt = null;
        due = null;
      },
      // What to show now, and when to ask again (null: only on the next event).
      view() {
        const t = now();
        advance(t);
        const next = clearAt !== null && due !== null ? Math.min(clearAt, due) : clearAt !== null ? clearAt : due;
        return { text: shown ? shown.text : "", next };
      },
    };
  }

  // The bubble's notice when the microphone does not open, from the
  // getUserMedia error's name: blocked (by the user or the system), missing,
  // held by another app, or anything else.
  const MIC_NOTICES = {
    NotAllowedError: "Microphone blocked",
    NotFoundError: "No microphone",
    NotReadableError: "Microphone in use by another app",
  };
  function micNotice(name) {
    return Object.prototype.hasOwnProperty.call(MIC_NOTICES, name) ? MIC_NOTICES[name] : "Microphone unavailable";
  }

  // ---- Readings ------------------------------------------------------------

  // Kana, hangul or Han characters: a line the worker may have readings for.
  const CJK = /[ᄀ-ᇿ぀-ヿㄱ-ㆎ㐀-䶿一-鿿가-힣豈-﫿]/;
  function needsReadings(text) {
    return typeof text === "string" && CJK.test(text);
  }

  // Lines kept, and asked about at once.
  const READINGS_KEPT = 32;
  const READINGS_ASKING = 4;

  // The readings of the lines shown: `ask(text)` resolves to the worker's
  // { lang, segments: [{ text, reading? }] } (or null), and `ready()` is
  // called when one arrives. `get(text)` is the line's readings, else those
  // of the longest line it grew from (its words shown so far), else null;
  // it asks for the line's own once. Keeps READINGS_KEPT lines.
  function readings(ask, ready) {
    const kept = new Map(); // text -> line, oldest first; null: no readings
    const asking = new Set();
    function keep(text, line) {
      kept.delete(text);
      kept.set(text, line);
      while (kept.size > READINGS_KEPT) kept.delete(kept.keys().next().value);
    }
    function grownFrom(text) {
      let best = null;
      let length = 0;
      for (const [known, line] of kept) {
        if (line && known.length > length && text.startsWith(known)) {
          best = line;
          length = known.length;
        }
      }
      return best;
    }
    return {
      get(text) {
        if (!needsReadings(text)) return null;
        if (kept.has(text)) return kept.get(text);
        if (!asking.has(text) && asking.size < READINGS_ASKING) {
          asking.add(text);
          Promise.resolve()
            .then(() => ask(text))
            .catch(() => null)
            .then((line) => {
              asking.delete(text);
              keep(text, valid(line, text) ? line : null);
              if (ready) ready();
            });
        }
        return grownFrom(text);
      },
      get size() {
        return kept.size;
      },
    };
  }

  // Readings whose segments, joined, are the start of `text` (all of it, when
  // asked about `text` itself).
  function valid(line, text) {
    if (!line || !Array.isArray(line.segments)) return false;
    let joined = "";
    for (const s of line.segments) {
      if (!s || typeof s.text !== "string" || (s.reading !== undefined && typeof s.reading !== "string")) return false;
      joined += s.text;
    }
    return text.startsWith(joined);
  }

  // Draws `text` into `el`: each segment of `line` with a reading as
  // <ruby>text<rt>reading</rt></ruby>, the rest as plain text (all of it
  // when `line` is null or not for `text`). Text only, never markup. The
  // line is first set whole as the element's text, so a line without
  // readings is just that. The element's `lang` is the line's, for the right
  // glyph forms of Han characters, and `ruby` is set while any reading shows.
  function renderLine(el, text, line) {
    el.textContent = text;
    const ok = !!line && valid(line, text) && line.segments.some((s) => s.reading);
    if (ok) {
      const doc = el.ownerDocument;
      const nodes = [];
      let rest = text;
      for (const s of line.segments) {
        if (s.reading) {
          const ruby = doc.createElement("ruby");
          ruby.appendChild(doc.createTextNode(s.text));
          const rt = doc.createElement("rt");
          rt.textContent = s.reading;
          ruby.appendChild(rt);
          nodes.push(ruby);
        } else if (s.text) {
          nodes.push(doc.createTextNode(s.text));
        }
        rest = rest.slice(s.text.length);
      }
      if (rest) nodes.push(doc.createTextNode(rest));
      el.replaceChildren(...nodes);
    }
    if (ok && line.lang && line.lang !== "und") el.lang = line.lang;
    else el.removeAttribute("lang");
    el.classList.toggle("ruby", ok);
  }

  root.DroidCaptions = {
    create,
    chunk,
    sentences,
    hold,
    micNotice,
    needsReadings,
    readings,
    renderLine,
    LINE_CHARS,
    SAY_MS_PER_CHAR,
    LINGER_MS,
    LEAD_MS,
    MAX_LEAD_MS,
    READINGS_KEPT,
  };
})(typeof globalThis !== "undefined" ? globalThis : window);
