app = (function () {
  // Frets run from bass to treble. Extra bass notes keep all six strings playable.
  const tuning = [40, 45, 50, 55, 59, 64];
  const shapes = {
    C:  [3, 3, 2, 0, 1, 0],
    D:  [2, 0, 0, 2, 3, 2],
    E:  [0, 2, 2, 1, 0, 0],
    G:  [3, 2, 0, 0, 0, 3],
    A:  [0, 0, 2, 2, 2, 0],
    Am: [0, 0, 2, 2, 1, 0],
    Dm: [1, 0, 0, 2, 3, 1],
    Em: [0, 2, 2, 0, 0, 0]
  };
  const chords = Object.keys(shapes);
  const notes = "C C# D D# E F F# G G# A A# B".split(" ");
  const saved = host.load();
  let chord = saved && chords.indexOf(saved.chord) >= 0 ? saved.chord : "G";
  let start = -1, action = "", events = [];
  const bars = ["G", "Em", "Am", "D", "G", "C", "D", "G"];
  const bar = 2240;

  function pitch(key, i) {
    return tuning[i] + shapes[key][i];
  }

  function play(key, i, delay) {
    host.sound("pluck", pitch(key, i), delay);
    events.push({i: i, at: start + delay});
  }

  function sweep(key, delay, up, count, gap) {
    for (let j = 0; j < count; j++)
      play(key, up ? 5 - j : j, delay + gap * j);
  }

  function song() {
    // A fingerpicked bass and treble phrase with a brushed backbeat.
    const patterns = [
      [0, 3, 5, 4, 2, 3, 4, 5],
      [0, 4, 3, 5, 2, 4, 5, 3],
      [1, 3, 4, 5, 1, 5, 4, 3],
      [2, 5, 4, 3, 2, 4, 3, 4]
    ];
    bars.forEach(function (key, n) {
      const t = n * bar;
      if (n === 7) {
        sweep(key, t, false, 6, 90);
        play(key, 3, t + 840);
        sweep(key, t + 1120, false, 6, 42);
        return;
      }
      const pattern = patterns[n % 4];
      pattern.forEach(function (i, beat) {
        if (beat === 4) sweep(key, t + 1120, true, 3, 32);
        if (beat === 0 && n >= 4) sweep(key, t, false, 6, 30);
        else play(key, i, t + beat * 280);
      });
    });
  }

  function press(name) {
    const now = host.now();
    const picking = /^String[1-6]$/.test(name);
    if (picking && /^String[1-6]$/.test(action)) {
      events = events.filter(function (e) {
        return e.i !== 6 - Number(name[6]) && now < e.at + 320;
      });
    } else {
      host.hush();
      events = [];
    }
    start = now;
    action = name;
    if (chords.indexOf(name) >= 0) {
      chord = name;
      host.save({chord: chord});
    } else if (name === "Song") song();
    else if (name === "Down" || name === "Up")
      sweep(chord, 0, name === "Up", 6, 60);
    else if (picking) play(chord, 6 - Number(name[6]), 0);
  }

  function draw(c) {
    const now = host.now(), elapsed = now - start;
    const playing = action === "Song" && elapsed < bars.length * bar;
    const n = Math.floor(elapsed / bar);
    const key = playing ? bars[n] : chord;
    const active = [];
    events.forEach(function (e) {
      if (now >= e.at && now < e.at + 320) active[e.i] = true;
    });
    const bg = "#101b22", gold = "#ffcb57", cream = "#fff2d7";
    c.rect(0, 0, 672, 520, bg);
    for (let i = 0; i < 6; i++) {
      const h = [12, 24, 36, 28, 18, 10][i];
      c.rect(17 + i * 6, 29 - h / 2, 4, h, gold);
    }
    c.text(66, 16, 4, cream, "GUITAR");
    c.text(236, 20, 3, gold, key);
    if (playing) {
      c.text(328, 13, 2, cream, "PORCH LIGHT     " + (n + 1) + " / 8");
      c.rect(328, 37, 328, 5, "#41515a");
      c.rect(328, 37, Math.floor(328 * elapsed / (bar * 8)), 5, gold);
    } else c.text(355, 22, 2, "#b9ced0", "TAP 1-6 TO PLUCK A STRING");
    chords.forEach(function (k, j) {
      c.button(k, 12 + j * 82, 60, 74, 52, k === key, k);
    });

    // Spruce top, rosette and rosewood neck.
    c.rect(126, 128, 534, 300, "#d29149");
    for (let j = 0; j < 60; j++)
      c.rect(416, 129 + j * 5, 244, 2, ["#d99751","#cc8742","#df9e56"][j % 3]);
    function disk(x, y, r, color) {
      for (let dy = -r; dy <= r; dy++) {
        const dx = Math.floor(Math.sqrt(r*r - dy*dy));
        c.rect(x - dx, y + dy, 2*dx + 1, 1, color);
      }
    }
    disk(526, 278, 98, "#512b20");
    disk(526, 278, 93, "#ffdb8b");
    disk(526, 278, 88, "#211615");
    c.rect(630, 131, 19, 294, "#593427");
    c.rect(631, 137, 5, 282, cream);
    c.rect(126, 128, 290, 300, "#442a25");
    for (let j = 0; j < 30; j++)
      c.rect(126, 130 + j * 10, 290, 3, j % 2 ? "#4c3027" : "#402621");
    [144, 240, 330, 414].forEach(function (x, j) {
      c.rect(x - 3, 128, j ? 5 : 9, 300, j ? "#b4a592" : cream);
      c.rect(x - 3, 128, 2, 300, cream);
    });
    for (let i = 0; i < 6; i++) {
      const y = 403 - i * 50, lit = !!active[i];
      const label = (6 - i) + " " + notes[pitch(key, i) % 12];
      c.button("String" + (6 - i), 12, y - 22, 106, 44, lit, label);
      const w = 6 - i, top = y - Math.floor(w / 2);
      c.rect(126, top + 3, 514, w, "#281912");
      c.rect(126, top, 514, w, lit ? gold : "#ae8653");
      c.rect(126, top, 514, lit ? 3 : 1, lit ? "#ffff78" : cream);
      c.rect(638, y - 5, 9, 10, "#201915");
      const fret = shapes[key][i];
      if (fret) {
        const x = [0, 194, 285, 372][fret];
        c.rect(x - 13, y - 16, 26, 32, lit ? cream : gold);
        c.rect(x - 16, y - 12, 32, 24, lit ? cream : gold);
        c.text(x - 8, y - 10, 3, bg, String(fret));
      }
    }
    c.button("Down", 12, 444, 210, 62, action === "Down" && elapsed < 620, "Strum down");
    c.button("Up", 230, 444, 194, 62, action === "Up" && elapsed < 620, "Strum up");
    c.button(playing ? "Stop" : "Song", 432, 444, 228, 62, playing, playing ? "Stop song" : "Play song");
  }
  return {draw: draw, press: press};
})();
