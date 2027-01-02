var app = (function () {
    const ink = "#101831", white = "#f6f9ff", mint = "#55efc1", gold = "#ffda68";
    const colors = {
        k: ink, w: white, m: mint, g: "#24bd91", y: gold, o: "#ff973f",
        r: "#ff536e", p: "#ffa4b9", b: "#57caff", a: "#4184ec",
        v: "#be99ff", d: "#8964dd", t: "#b96a41"
    };
    const robot = [
        ".....y.....",".....w.....",".mmmmmmmmm.","mmgggggggmm",
        "gmkkkkkkkmg","gmkwkkkwkmg","gmkkkkkkkmg",".mmmmmmmmm.","...gg.gg..."
    ];
    const back = [
        ".wwwww.","ww...ww","ww...ww","....www","..wwww.","..ww...",".......","..ww...","..ww..."
    ];
    const pictures = [
        [".rrr...rrr.","rpppr.rrrrr","rpwprrrrrrr","rprrrrrrrrr","rrrrrrrrrrr",
         ".rrrrrrrrr.","..rrrrrrr..","...rrrrr...","....rrr....",".....r....."],
        [".....y.....","..y.....y..","...yyyyy...","..yyyyyyy..","..ykyyyky..",
         "y.yyyyyyy.y","..yykkkyy..","..oyyyyyo..","...ooooo...","..y.....y..",".....y....."],
        ["....vvv....","..vvvvvvv..",".vvvvvvvvv.",".vvkwvvkwv.",".vvkkvvkkv.",
         ".vpvvvvvpv.","vvvkvvvkvvv","vvvvkkkvvvv","dvvvvvvvvvd","dvvvdvvdvvd","dd..dd...dd"],
        [".o.......o.",".oo.....oo.",".opooooopo.",".ooyoyoyoo.","ooooooooooo",
         "ookkoookkoo","ookkoookkoo","ooowwpwwooo",".owwwkwwwo.","..owwwwwo.."],
        [".....m.....","....mmm....","...mmmmm...","..mmmmmmm..","...ggggg...",
         "..mmmmmmm..",".mmmmmmmmm.","..ggggggg..",".mmmmmmmmm.","ggggggggggg","....ttt....","....ttt...."],
        ["....aaa....","..bbbbbb...","..bbbwbbb..b",".bbbbbbbbb.b","bbkkbbbabbab",
         "bbkkbbbaaaab","bbbbbbbabbbb",".bbaabbbb..b","..bbbbbb...b","....aaa....."]
    ];

    function sprite(c, rows, cx, cy, scale) {
        const y = cy - Math.floor(rows.length * scale / 2);
        rows.forEach(function (row, i) {
            const x = cx - Math.floor(row.length * scale / 2);
            for (let j = 0; j < row.length;) {
                let end = j + 1;
                while (row[end] === row[j]) end++;
                if (row[j] !== ".")
                    c.rect(x + j * scale, y + i * scale, (end - j) * scale, scale, colors[row[j]]);
                j = end;
            }
        });
    }

    const saved = host.load();
    let best = saved && saved.best, deck, matched, first, second, moves, pairs, record;
    function deal() {
        deck = [0,1,2,3,4,5,0,1,2,3,4,5];
        for (let i = deck.length - 1; i > 0; i--) {
            const j = Math.floor(Math.random() * (i + 1));
            const temp = deck[i];
            deck[i] = deck[j];
            deck[j] = temp;
        }
        matched = Array(12).fill(false);
        first = second = -1;
        moves = pairs = 0;
        record = false;
    }
    deal();

    function press(name) {
        if (name === "new") {
            deal();
            return;
        }
        const i = Number(name) - 1;
        if (!Number.isInteger(i) || i < 0 || i >= 12 || matched[i]) return;
        if (second >= 0) first = second = -1;
        if (first === i) return;
        if (first < 0) {
            first = i;
            host.sound("click", 65, 0);
            return;
        }
        moves++;
        if (deck[first] !== deck[i]) {
            second = i;
            host.sound("pluck", 48, 0);
            return;
        }
        matched[first] = matched[i] = true;
        first = -1;
        pairs++;
        host.sound("bell", 76, 0);
        if (pairs === 6) {
            record = !best || moves < best;
            if (record) {
                best = moves;
                host.save({best: best});
            }
            host.sound("bell", 88, 230);
        }
    }

    function card(c, i) {
        const x = 17 + (i % 4) * 162, y = 80 + Math.floor(i / 4) * 130;
        const done = matched[i], up = done || first === i || second === i;
        const edge = done ? mint : up ? gold : "#708eff";
        if (!done && (first !== i || second >= 0))
            c.button(String(i + 1), x, y, 152, 120, false, "");
        c.rect(x, y, 152, 120, edge);
        c.rect(x+3, y+3, 146, 114, done ? "#173644" : up ? "#303351" : "#334eb2");
        c.text(x+10, y+10, 2, up ? edge : "#c8d9ff", String(i+1));
        if (up) {
            sprite(c, pictures[deck[i]], x+76, y+61, 8);
            if (done) sprite(c, ["....m","...mm","m.mm.",".mm.."], x+134, y+17, 4);
        } else {
            sprite(c, back, x+76, y+60, 7);
            sprite(c, [".b.","bbb",".b."], x+121, y+31, 4);
            sprite(c, [".v.","vvv",".v."], x+32, y+88, 5);
        }
    }

    function draw(c) {
        c.rect(0,0,672,520,ink);
        sprite(c,robot,45,39,5);
        c.text(85,26,4,white,"Memory");
        c.text(263,12,2,"#adbfed","MOVES");
        c.text(263,36,3,white,String(moves));
        c.text(390,12,2,gold,"BEST");
        c.text(390,36,3,gold,best ? String(best) : "--");
        c.button("new",509,13,146,52,pairs === 6,pairs === 6 ? "Play again" : "New game");
        for (let i = 0; i < 12; i++) card(c,i);
        let message = "Pick a card!";
        if (pairs === 6) message = record ? "You win! New best!" : "You found them all!";
        else if (second >= 0) message = "No match. Pick again!";
        else if (first >= 0) message = "Find its match!";
        else if (pairs) message = "A pair! Pick again.";
        c.text(18,480,3,second >= 0 || record ? gold : white,message);
        c.text(430,484,2,mint,"PAIRS " + pairs + "/6");
        for (let i = 0; i < 6; i++)
            c.rect(548 + i*18, 483, 14, 16, i < pairs ? mint : "#394970");
    }
    return {draw: draw, press: press};
})();
