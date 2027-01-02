var app = (function () {
    const bg = "#0b141e", panel = "#122330", white = "#eff7ff";
    const mint = "#56edc4", muted = "#a2b9ca", gold = "#ffcf51";
    const presets = [10, 30, 60, 180, 300, 600, 900, 1800];
    let mode = "Ready", deadline = 0, remaining = 0, total = 0, nextBell = 0;

    function left(now) {
        return mode === "Running" ? Math.max(0, deadline - now) : remaining;
    }

    function update(now) {
        if (mode === "Running" && now >= deadline) {
            mode = "Time up!";
            remaining = 0;
            nextBell = now;
        }
        if (mode === "Time up!" && now >= nextBell) {
            host.sound("bell", 84, 0);
            host.sound("bell", 84, 300);
            nextBell = now + 1500;
        }
    }

    function press(name) {
        const now = host.now();
        update(now);
        if (name === "cancel" || name === "stop") {
            host.hush();
            mode = "Ready";
            total = remaining = 0;
        } else if (name === "add") {
            if (left(now) > 5999000 - 60000) return;
            if (mode === "Time up!") {
                host.hush();
                total = 0;
            }
            remaining = left(now) + 60000;
            total += 60000;
            if (mode !== "Paused") {
                deadline = now + remaining;
                mode = "Running";
            }
        } else if (name === "pause" && mode === "Running") {
            remaining = left(now);
            mode = "Paused";
        } else if (name === "resume" && mode === "Paused") {
            deadline = now + remaining;
            mode = "Running";
        } else if (mode === "Ready") {
            for (const seconds of presets) {
                if (name === "set" + seconds) {
                    total = seconds * 1000;
                    deadline = now + total;
                    mode = "Running";
                    break;
                }
            }
        }
    }

    function clock(ms) {
        const s = Math.ceil(ms / 1000);
        return String(Math.floor(s / 60)).padStart(2, "0") + ":" +
            String(s % 60).padStart(2, "0");
    }

    // Seven segments with tapered ends.
    function digit(c, x, y, value, color) {
        const bits = [63, 6, 91, 79, 102, 109, 125, 7, 127, 111][value];
        function bar(dx, dy, vertical) {
            for (let i = 0; i < 18; i++) {
                const inset = Math.abs(2 * i - 17) >> 1;
                const length = (vertical ? 65 : 84) - 2 * inset;
                if (vertical) c.rect(x+dx+i, y+dy+inset, 1, length, color);
                else c.rect(x+dx+inset, y+dy+i, length, 1, color);
            }
        }
        if (bits & 1) bar(11, 0);
        if (bits & 2) bar(88, 11, true);
        if (bits & 4) bar(88, 80, true);
        if (bits & 8) bar(11, 138);
        if (bits & 16) bar(0, 80, true);
        if (bits & 32) bar(0, 11, true);
        if (bits & 64) bar(11, 69);
    }

    function draw(c) {
        const ms = left(host.now());
        const ready = mode === "Ready", paused = mode === "Paused", alarm = mode === "Time up!";
        const accent = paused || alarm ? gold : mint;
        c.rect(0, 0, 672, 520, bg);
        // Stopwatch
        c.rect(24, 22, 30, 26, accent);
        c.rect(28, 26, 22, 18, bg);
        c.rect(32, 14, 14, 4, accent);
        c.rect(37, 18, 4, 4, accent);
        c.rect(37, 29, 4, 8, accent);
        c.rect(37, 35, 9, 3, accent);
        c.text(70, 22, 3, white, "Kitchen timer");
        c.text(648 - mode.length * 18, 22, 3, accent, mode);

        c.rect(24, 66, 624, 218, panel);
        const time = clock(ms);
        digit(c, 82, 93, time[0], accent);
        digit(c, 202, 93, time[1], accent);
        digit(c, 364, 93, time[3], accent);
        digit(c, 484, 93, time[4], accent);
        for (const y of [132, 192]) c.rect(327, y, 18, 18, accent);
        c.rect(24, 278, 624, 6, "#294052");
        if (ms > 0) c.rect(24, 278, Math.ceil(624 * ms / total), 6, accent);

        if (ready) {
            c.text(24, 310, 3, muted, "Quick start");
            c.button("add", 450, 296, 198, 48, false, "+1 min");
            presets.forEach(function (seconds, i) {
                const label = seconds < 60 ? seconds + " sec" : seconds / 60 + " min";
                c.button("set" + seconds, 24 + i%4 * 159, 356 + Math.floor(i/4)*76,
                         147, 64, false, label);
            });
        } else if (alarm) {
            c.text(201, 320, 3, gold, "Timer finished!");
            c.button("stop", 24, 374, 624, 122, true, "Stop alarm");
        } else {
            c.text(24, 318, 2, muted, "ELAPSED");
            c.text(24, 348, 3, white, clock(total - Math.ceil(ms / 1000) * 1000));
            c.text(492, 318, 2, muted, "TOTAL");
            const duration = clock(total);
            c.text(492, 348, duration.length > 7 ? 2 : 3, white, duration);
            c.button("add", 208, 310, 256, 66, false, ms > 5939000 ? "At limit" : "+1 min");
            c.button(paused ? "resume" : "pause", 24, 402, 354, 94, true, paused ? "Resume" : "Pause");
            c.button("cancel", 390, 402, 258, 94, false, "Cancel");
        }
    }
    return {draw, press, turn: function () { update(host.now()); }};
})();
