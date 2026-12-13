// Unit tests for captions.js, run in headless Chrome by tests/captions.rs
// (no Node needed). Evaluated after captions.js; the value of the last
// expression is (a promise of) the list of failures, empty when all pass.
(async () => {
  const C = globalThis.DroidCaptions;
  const failures = [];
  const eq = (name, got, want) => {
    const g = JSON.stringify(got);
    const w = JSON.stringify(want);
    if (g !== w) failures.push(`${name}: got ${g}, want ${w}`);
  };
  const ok = (name, cond, detail) => {
    if (!cond) failures.push(`${name}${detail === undefined ? "" : `: ${JSON.stringify(detail)}`}`);
  };
  const clock = () => {
    const c = { t: 1000 };
    c.now = () => c.t;
    return c;
  };
  // The text shown at each of `times`.
  const at = (clk, cap, times) =>
    times.map((t) => {
      clk.t = t;
      return cap.view().text;
    });

  // Plays streamed `pieces` ({ t, text }) into `cap`, the voice audible
  // after a pause at each of the times `voice`, looking every 10 ms. The lines as they ended, each
  // with when it first showed and the index of the piece of its first word.
  const play = (cap, clk, pieces, voice) => {
    const lines = [];
    let shown = "";
    let words = 0; // the words of the lines before
    let i = 0;
    const end = pieces[pieces.length - 1].t + 10_000;
    for (clk.t = pieces[0].t; clk.t < end; clk.t += 10) {
      while (i < pieces.length && pieces[i].t <= clk.t) cap.spoken("t1", pieces[i++].text);
      if (voice.some((v) => v > clk.t - 10 && v <= clk.t)) cap.audible();
      const text = cap.view().text;
      if (text === shown) continue;
      if (shown && text.startsWith(shown)) lines[lines.length - 1].text = text;
      else {
        if (lines.length) words += lines[lines.length - 1].text.split(" ").length;
        lines.push({ text, at: clk.t, word: words });
      }
      shown = text;
    }
    // The piece of each line's first word, counting a word in pieces once.
    const starts = [];
    pieces.forEach((p, k) => {
      if (k === 0 || /^\s/.test(p.text)) starts.push(k);
    });
    for (const l of lines) l.word = starts[l.word];
    return lines;
  };

  // ---- Chunking ----------------------------------------------------------

  eq("sentences: whole ones and the rest", C.sentences("One. Two! Three? Fou", false), { done: ["One.", "Two!", "Three?"], rest: " Fou" });
  eq("sentences: a dot needs a space after it", C.sentences("Version 1.5 is out.", false), { done: [], rest: "Version 1.5 is out." });
  eq("sentences: final takes the rest", C.sentences("Done now", true), { done: ["Done now"], rest: "" });
  eq("chunk: short stays whole", C.chunk("Hello there."), ["Hello there."]);
  const long =
    "When you come home tonight, the lights in the kitchen, the hall and the living room will be on, and the heating will be at twenty-one degrees.";
  const lines = C.chunk(long);
  ok("chunk: every line fits two rows", lines.every((l) => Array.from(l).length <= C.LINE_CHARS), lines);
  eq("chunk: nothing is left out", lines.join(" "), long);
  ok("chunk: cut at a clause mark", lines[0].endsWith(","), lines);
  const noMarks = "word ".repeat(40).trim();
  const plain = C.chunk(noMarks);
  ok("chunk: else at a space", plain.every((l) => !l.startsWith(" ") && !l.endsWith(" ") && l.split(" ").every((w) => w === "word")), plain);
  const solid = "x".repeat(200);
  eq("chunk: else at a full line", C.chunk(solid).map((l) => l.length), [84, 84, 32]);

  // ---- Pacing ------------------------------------------------------------

  {
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started("r1");
    cap.delta("r1", "Hello there, I am the droid. ");
    cap.delta("r1", "I can see you now. ");
    // The second line is heard 29 characters after the first.
    const second = 1000 + 29 * C.SAY_MS_PER_CHAR;
    eq("pacing: lines in time with the voice", at(clk, cap, [1000, second - 1, second]), [
      "Hello there, I am the droid.",
      "Hello there, I am the droid.",
      "I can see you now.",
    ]);
  }
  {
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started("r1");
    // A short line, then another right after it: the first stays its reading time.
    cap.delta("r1", "Hi. Okay. ");
    clk.t = 1000;
    eq("pacing: first shown at once", cap.view().text, "Hi.");
    const v = cap.view();
    ok("pacing: a short line holds at least 0.833 s", v.next >= 1000 + 833, v);
    eq("pacing: then the next", at(clk, cap, [1000 + 832, 1000 + 833]), ["Hi.", "Okay."]);
  }
  {
    const clk = clock();
    const cap = C.create({ now: clk.now });
    eq("no lines before the audio starts", (cap.delta("r1", "Too early. "), cap.view().text), "");
    cap.started("r1");
    eq("shown once it starts", cap.view().text, "Too early.");
    // The last line stays until the droid talks again...
    clk.t = 60_000;
    eq("the last line stays", cap.view().text, "Too early.");
    // ...or until shortly after the call ends.
    cap.ended();
    eq("still there just after the end", cap.view().text, "Too early.");
    clk.t += C.LINGER_MS;
    eq("gone after the linger", cap.view().text, "");
  }

  // ---- Barge-in ----------------------------------------------------------

  {
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started("r1");
    cap.delta("r1", "Hello there, I am the droid. I can see you now. ");
    cap.delta("r1", "This third line belongs to the cut reply. ");
    eq("barge-in: the lines before the cut", at(clk, cap, [1000, 3000]), ["Hello there, I am the droid.", "I can see you now."]);
    clk.t = 1000 + 2600;
    cap.cut();
    cap.delta("r1", "Words after the cut never show.");
    cap.done("r1", "Hello there, I am the droid. I can see you now. This third line belongs to the cut reply. Words after the cut never show.");
    eq("barge-in: what is on screen stays, the rest never shows", at(clk, cap, [3600, 5000, 20_000]), [
      "I can see you now.",
      "I can see you now.",
      "I can see you now.",
    ]);
    eq("barge-in: nothing more is due", cap.view().next, null);
    cap.started("r2");
    cap.done("r2", "Okay, I stopped.");
    eq("barge-in: the next reply shows", cap.view().text, "Okay, I stopped.");
  }
  {
    // A line shown just before the cut does not hold back the next reply:
    // its voice is already speaking.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started("r1");
    cap.delta("r1", "Hello there, I am the droid. I can see you now. This third line belongs to the cut reply. ");
    at(clk, cap, [1000, 3000]);
    clk.t = 4300;
    eq("cut just after a line: it shows", cap.view().text, "This third line belongs to the cut reply.");
    cap.cut("r1");
    clk.t = 4400;
    cap.started("r2");
    cap.done("r2", "Okay, I stopped.");
    eq("cut just after a line: the next reply shows at once", cap.view().text, "Okay, I stopped.");
  }
  {
    // Without response ids: the cut ends the playing reply, and a line
    // already due when it came still shows.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started();
    cap.delta(undefined, "First words here. Second words come later. ");
    cap.cut();
    clk.t = 20_000;
    eq("barge-in without ids: the cut reply ends", cap.view().text, "First words here.");
    cap.started();
    cap.delta(undefined, "A new reply. ");
    eq("barge-in without ids: the next reply shows", cap.view().text, "A new reply.");
  }
  {
    // `done` fills in what the deltas missed.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started("r1");
    cap.delta("r1", "Only part");
    cap.done("r1", "Only part of it arrived.");
    eq("done: completes the reply", cap.view().text, "Only part of it arrived.");
  }
  {
    // A reply that never started is dropped when a later one starts.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.delta("r1", "Never heard. ");
    cap.started("r2");
    cap.delta("r2", "Heard instead. ");
    eq("an unheard reply never shows", cap.view().text, "Heard instead.");
  }

  // ---- Replies without ids -------------------------------------------------

  {
    // A finished reply is over: the next one without an id is a new reply.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started();
    cap.delta(undefined, "First reply. ");
    cap.done(undefined, "First reply.");
    eq("no ids: the first reply shows", cap.view().text, "First reply.");
    clk.t = 10_000;
    cap.delta(undefined, "Second reply. ");
    cap.started();
    cap.done(undefined, "Second reply.");
    eq("no ids: a reply after a done shows", cap.view().text, "Second reply.");
  }
  {
    // A new start while the current reply has started (its done never came)
    // is the next reply's.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started();
    cap.delta(undefined, "First reply. ");
    eq("no ids: the first start's reply", cap.view().text, "First reply.");
    clk.t = 10_000;
    cap.started();
    cap.delta(undefined, "Second reply. ");
    eq("no ids: a second start begins a new reply", cap.view().text, "Second reply.");
  }

  // ---- The call ending ---------------------------------------------------

  {
    // Lines already heard and due within the linger still show.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started("r1");
    cap.delta("r1", "First line here. Second line follows soon. ");
    eq("ended: the first line", cap.view().text, "First line here.");
    clk.t = 1500;
    cap.ended();
    const second = 1000 + 17 * C.SAY_MS_PER_CHAR;
    eq("ended: a waiting line still shows", at(clk, cap, [second - 1, second]), ["First line here.", "Second line follows soon."]);
    eq("ended: then the strip empties", at(clk, cap, [1500 + C.LINGER_MS - 1, 1500 + C.LINGER_MS]), ["Second line follows soon.", ""]);
  }
  {
    // A line due after the linger never shows.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.started("r1");
    const first = `${"word ".repeat(15).trim()}.`;
    cap.delta("r1", `${first} Late. `);
    eq("ended: the long line", cap.view().text, first);
    cap.ended();
    clk.t = 1000 + 81 * C.SAY_MS_PER_CHAR;
    eq("ended: a line due after the linger never shows", cap.view().text, "");
    eq("ended: nothing is due", cap.view().next, null);
  }
  // ---- Streamed replies (GPT-Live: words arrive as they are said) -------

  {
    // Words show as they are heard: their arrival plus the lead, 250 ms
    // until the voice is heard. The line grows; a sentence starts a new one.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    const lead = C.LEAD_MS;
    cap.spoken("t1", " Hello");
    eq("streamed: a word shows once heard", at(clk, cap, [1000, 1000 + lead - 1, 1000 + lead]), ["", "", "Hello"]);
    clk.t = 1300;
    cap.spoken("t1", " there.");
    eq("streamed: the line grows", at(clk, cap, [1300 + lead - 1, 1300 + lead]), ["Hello", "Hello there."]);
    clk.t = 1600;
    cap.spoken("t1", " When you come home tonight,");
    eq("streamed: a new sentence, a new line, once the last stayed its reading time", at(clk, cap, [1250 + 832, 1250 + 833]), [
      "Hello there.",
      "When you come home tonight,",
    ]);
    clk.t = 3800;
    cap.spoken("t1", " the lights");
    eq("streamed: a new line after a clause past 24 characters", at(clk, cap, [3800 + lead]), ["the lights"]);
    clk.t = 4300;
    cap.spoken("t1", " will be on");
    clk.t = 4400;
    cap.done("t1", "Hello there. When you come home tonight, the lights will be on");
    eq("streamed: done shows what waits at once", cap.view().text, "the lights will be on");
  }
  {
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.spoken("t1", "Hello there, I am");
    eq("streamed: a short clause stays on its line", at(clk, cap, [1000 + C.LEAD_MS]), ["Hello there, I am"]);
  }
  {
    // The voice becomes audible 400 ms after the first words: the reply's
    // later words show 400 ms after they arrive, and so do the next reply's.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.spoken("t1", " The sun");
    clk.t = 1400;
    cap.audible();
    eq("audible: the first words showed at the default lead", cap.view().text, "The sun");
    clk.t = 1500;
    cap.spoken("t1", " sets.");
    eq("audible: later words at the measured lead", at(clk, cap, [1899, 1900]), ["The sun", "The sun sets."]);
    cap.done("t1", "The sun sets.");
    // The next reply's first line waits for its voice: at most its lead and 250 ms more.
    clk.t = 9000;
    cap.spoken("t2", " Next");
    eq("audible: a sentence waits for its voice", at(clk, cap, [9000 + 599]), ["The sun sets."]);
    clk.t = 9600;
    cap.audible();
    eq("audible: and shows as it is heard", cap.view().text, "Next");
    clk.t = 9700;
    cap.spoken("t2", " one.");
    eq("audible: its words at the lead measured then", at(clk, cap, [10299, 10300]), ["Next", "Next one."]);
    clk.t = 20_000;
    cap.spoken("t3", " Again.");
    eq("audible: no voice, a sentence shows a second after its words", at(clk, cap, [20_000 + C.MAX_LEAD_MS - 1, 20_000 + C.MAX_LEAD_MS]), [
      "Next one.",
      "Again.",
    ]);
  }
  {
    // The voice heard before the words: they come late, and show at once.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.audible();
    clk.t = 1200;
    cap.spoken("t1", " Late words.");
    eq("audible first: words show as they arrive", cap.view().text, "Late words.");
  }
  {
    // A voice heard long before the words, or long after: not their start.
    // Each line then shows a second after its words.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.audible();
    const words = 1000 + C.MAX_LEAD_MS + 1;
    clk.t = words;
    cap.spoken("t1", " Words.");
    eq("audible: long before the words, not their voice", at(clk, cap, [words + C.MAX_LEAD_MS - 1, words + C.MAX_LEAD_MS]), ["", "Words."]);
    clk.t += C.MAX_LEAD_MS + 1;
    cap.audible();
    const more = clk.t + 10;
    clk.t = more;
    cap.spoken("t1", " More");
    eq("audible: long after the words, not their voice", at(clk, cap, [more + C.MAX_LEAD_MS - 1, more + C.MAX_LEAD_MS]), ["Words.", "More"]);
  }
  {
    // GPT-Live's pace (65 ms a character, a pause at each sentence and
    // comma), its words ahead of its voice by 340 ms at first and 120 ms
    // more each sentence, as on a real call: each line shows within 250 ms
    // of its first word heard. Shown at its last word, a line was 2.4 to
    // 5.4 s late on a real call.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    const text =
      "The sun hangs low over a calm horizon, turning the water a soft wash of orange and pink. " +
      "Small waves roll in slow and even, leaving thin lace on the sand. " +
      "The air tastes of salt and cooling breeze, carrying only the faintest hush. " +
      "Footprints trail off toward the dunes, already softening as the light fades.";
    const pieces = [];
    let t = 1000;
    let sentence = 0;
    for (const w of text.split(" ")) {
      const before = pieces.length ? pieces[pieces.length - 1].text : ".";
      if (/\.$/.test(before) && pieces.length) sentence += 1;
      // When it is heard; a sentence's or clause's first word, after a pause.
      pieces.push({ t, text: ` ${w}`, heard: t + 340 + 120 * sentence, first: /[.,]$/.test(before) });
      t += (w.length + 1) * 65 + (/\.$/.test(w) ? 450 : /,$/.test(w) ? 200 : 0);
    }
    const voice = pieces.filter((p) => p.first).map((p) => p.heard);
    const lines = play(cap, clk, pieces, voice);
    eq("pace: nothing is left out", lines.map((l) => l.text).join(" "), text);
    ok("pace: every line fits two rows", lines.every((l) => Array.from(l.text).length <= C.LINE_CHARS), lines);
    const late = lines.map((l) => ({ text: l.text, late: l.at - pieces[l.word].heard }));
    ok("pace: each line within 250 ms of its first word heard", late.length >= 8 && late.every((l) => Math.abs(l.late) <= 250), late);
  }
  {
    // A clause the voice does not pause before shows a second after its words.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.spoken("t1", " When you come home tonight,");
    clk.t = 1300;
    cap.audible();
    eq("no pause: the first line", cap.view().text, "When you come home tonight,");
    clk.t = 3000;
    cap.spoken("t1", " the lights");
    eq("no pause: a clause shows a second after its words", at(clk, cap, [3000 + C.MAX_LEAD_MS - 1, 3000 + C.MAX_LEAD_MS]), [
      "When you come home tonight,",
      "the lights",
    ]);
    clk.t = 3000 + C.MAX_LEAD_MS + C.LEAD_MS + 1;
    cap.audible();
    clk.t += 10;
    cap.spoken("t1", " will be on.");
    eq("no pause: a voice heard well after the line showed is not its start", at(clk, cap, [clk.t + 300]), ["the lights will be on."]);
  }
  {
    // A line that is full starts the next between words; a word that came
    // in pieces moves whole to the next line.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    const pieces = [];
    for (let k = 0; k < 40; k++) {
      const t = 1000 + k * 5 * 65;
      if (k === 16) pieces.push({ t, text: " wo" }, { t: t + 50, text: "rd" });
      else pieces.push({ t, text: " word" });
    }
    const lines = play(cap, clk, pieces, []);
    ok("streamed: a full line, cut between words", lines.length > 1 && lines.every((l) => l.text.length <= C.LINE_CHARS && l.text.split(" ").every((w) => w === "word")), lines);
    eq("streamed: nothing is left out", lines.map((l) => l.text).join(" "), "word ".repeat(40).trim());
  }
  {
    // A sentence's last word on a full line, its "." a piece of its own,
    // as on a real call: the word stays, and the "." joins it.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    const pieces = [];
    let t = 1000;
    for (const w of ("word ".repeat(15) + "horizon").split(" ")) {
      pieces.push({ t, text: ` ${w}` });
      t += 300;
    }
    pieces.push({ t, text: "." }, { t: t + 500, text: " Next." });
    const lines = play(cap, clk, pieces, []);
    eq("streamed: a lone mark joins a full line", lines.map((l) => l.text), [`${"word ".repeat(15)}horizon.`, "Next."]);
    ok("streamed: that line is no longer than a line", C.LINE_CHARS >= lines[0].text.length, lines);
  }
  {
    // A full line said faster than it is read (21 characters a second, as
    // GPT-Live can): the next shows when heard, not after its reading time.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    const words = "A quiet beach at sunset feels hushed as the light softens and the horizon glows".split(" ");
    const pieces = words.map((w, k) => ({ t: 1000 + k * 250, text: ` ${w}` }));
    const warm = 1000 + words.length * 250;
    pieces.push({ t: warm, text: " warm." });
    const lines = play(cap, clk, pieces, []);
    eq("streamed: the next line when heard", lines.map((l) => [l.text, l.at]), [
      [words.join(" "), 1000 + C.LEAD_MS],
      ["warm.", warm + C.LEAD_MS],
    ]);
  }
  {
    // Words that run on into a sentence with no space ("behind.The"): it
    // starts a line all the same.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    const lines = play(cap, clk, [
      { t: 1000, text: " A thin shine" },
      { t: 1300, text: " behind" },
      { t: 1600, text: "." },
      { t: 2400, text: "The air" },
      { t: 2700, text: " feels warm." },
    ], []);
    eq("streamed: a run-on sentence starts a line", lines.map((l) => l.text), ["A thin shine behind.", "The air feels warm."]);
  }
  {
    // Words of a cut reply that were not yet heard never show.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.spoken("t1", "I will turn it off now. ");
    clk.t = 1000 + C.LEAD_MS;
    eq("streamed: shown once heard", cap.view().text, "I will turn it off now.");
    cap.spoken("t1", "And then");
    cap.cut("t1");
    cap.spoken("t1", " something else. ");
    clk.t = 9000;
    eq("streamed: a cut reply's later words never show", cap.view().text, "I will turn it off now.");
    cap.spoken("t2", "Okay. ");
    clk.t += C.LEAD_MS;
    eq("streamed: the next reply shows", cap.view().text, "Okay.");
  }
  {
    // CJK: no spaces; a full stop ends a line.
    const clk = clock();
    const cap = C.create({ now: clk.now });
    cap.spoken("t1", "你好。");
    clk.t = 1100;
    cap.spoken("t1", "今天");
    eq("streamed: CJK sentences", at(clk, cap, [1000 + C.LEAD_MS, 1000 + C.LEAD_MS + 833]), ["你好。", "今天"]);
  }
  {
    eq("reading time: chars / 17 s, clamped", [C.hold("ab"), C.hold("x".repeat(34)), C.hold("x".repeat(500))], [833, 2000, 7000]);
  }

  // ---- The microphone's notice ----------------------------------------------

  eq(
    "microphone: says what happened",
    ["NotAllowedError", "NotFoundError", "NotReadableError", "AbortError", "OverconstrainedError", undefined, "toString"].map(C.micNotice),
    [
      "Microphone blocked",
      "No microphone",
      "Microphone in use by another app",
      "Microphone unavailable",
      "Microphone unavailable",
      "Microphone unavailable",
      "Microphone unavailable",
    ],
  );

  // ---- Readings: ruby over Chinese, Japanese and Korean ----------------------

  eq(
    "readings: asked for kana, hangul and Han text only",
    ["今日は", "カメラ", "银行", "같이", "Hello, world!", "9:30", ""].map(C.needsReadings),
    [true, true, true, true, false, false, false],
  );
  {
    // The worker's readings drawn as ruby: <rt> above each reading's text,
    // none over kana; the text as text, never markup.
    const el = document.createElement("div");
    const line = {
      lang: "ja",
      segments: [{ text: "今日", reading: "きょう" }, { text: "は" }, { text: "家", reading: "いえ" }, { text: "で<b>" }],
    };
    C.renderLine(el, "今日は家で<b>", line);
    eq("ruby: markup", el.innerHTML, "<ruby>今日<rt>きょう</rt></ruby>は<ruby>家<rt>いえ</rt></ruby>で&lt;b&gt;");
    eq("ruby: lang and class", [el.lang, el.classList.contains("ruby")], ["ja", true]);
    eq("ruby: the readings", Array.from(el.querySelectorAll("rt"), (rt) => rt.textContent), ["きょう", "いえ"]);
    // The readings of the line it grew from, then plain text for the rest.
    C.renderLine(el, "今日は家で<b>寿司", line);
    eq("ruby: grown line", el.innerHTML, "<ruby>今日<rt>きょう</rt></ruby>は<ruby>家<rt>いえ</rt></ruby>で&lt;b&gt;寿司");
    // Readings that are not for this line, or none: the plain line.
    C.renderLine(el, "行走", line);
    eq("ruby: readings for another line", [el.innerHTML, el.hasAttribute("lang"), el.classList.contains("ruby")], ["行走", false, false]);
    C.renderLine(el, "Hello.", null);
    eq("ruby: none", el.innerHTML, "Hello.");
    C.renderLine(el, "银行", { lang: "zh-Hans", segments: [{ text: "银", reading: "yín" }, { text: "行", reading: "háng" }] });
    eq("ruby: pinyin", [el.innerHTML, el.lang], ["<ruby>银<rt>yín</rt></ruby><ruby>行<rt>háng</rt></ruby>", "zh-Hans"]);
    C.renderLine(el, "", null);
    eq("ruby: empty", [el.innerHTML, el.classList.contains("ruby")], ["", false]);
  }
  {
    // The readings of the lines shown: asked once each, kept, Latin never
    // asked about; a line grown from one asked about gets its readings until
    // its own come.
    const asked = [];
    let ready = 0;
    const answers = {
      今日は: { lang: "ja", segments: [{ text: "今日", reading: "きょう" }, { text: "は" }] },
      今日は家: { lang: "ja", segments: [{ text: "今日", reading: "きょう" }, { text: "は" }, { text: "家", reading: "いえ" }] },
    };
    const r = C.readings(
      (text) => {
        asked.push(text);
        return Promise.resolve(answers[text] || null);
      },
      () => (ready += 1),
    );
    eq("readings: none yet", r.get("今日は"), null);
    eq("readings: Latin is never asked about", r.get("Hello"), null);
    r.get("今日は");
    await new Promise((done) => setTimeout(done, 0));
    eq("readings: asked once", asked, ["今日は"]);
    eq("readings: ready", ready, 1);
    eq("readings: kept", r.get("今日は"), answers["今日は"]);
    eq("readings: a grown line has its start's", r.get("今日は家"), answers["今日は"]);
    await new Promise((done) => setTimeout(done, 0));
    eq("readings: then its own", r.get("今日は家"), answers["今日は家"]);
    // Readings that do not match the line asked about are none.
    answers["银行"] = { lang: "zh-Hans", segments: [{ text: "别的", reading: "bié de" }] };
    r.get("银行");
    await new Promise((done) => setTimeout(done, 0));
    eq("readings: a wrong answer is none", r.get("银行"), null);
    eq("readings: asked", asked, ["今日は", "今日は家", "银行"]);
    // At most READINGS_KEPT lines are kept.
    for (let i = 0; i < C.READINGS_KEPT + 10; i++) r.get(`家${i}`);
    await new Promise((done) => setTimeout(done, 0));
    for (let i = 0; i < C.READINGS_KEPT + 10; i++) r.get(`家${i}`);
    await new Promise((done) => setTimeout(done, 0));
    ok("readings: kept within the cap", r.size <= C.READINGS_KEPT, r.size);
  }

  return failures;
})();
