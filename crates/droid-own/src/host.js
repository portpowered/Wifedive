// Makes `host` for the script, and answers with what the engine calls. `io` is the engine's side of it: what may
// be done is decided there, and this only gives it the shape that the guide describes.
(io) => {
  const { parse, stringify } = JSON;
  const { freeze } = Object;
  delete globalThis.Date;
  globalThis.host = freeze({
    now: () => io.now(),
    time: () => parse(io.time()),
    sound: (kind, note = 60, waitMs = 0) => {
      if (!io.sound(`${kind}`, +note, +waitMs)) {
        throw new Error(`host.sound: no sound ${kind}, or the note is not 24 to 96, or the wait not 0 to 600000`);
      }
    },
    hush: () => io.hush(),
    save: (object) => {
      const text = stringify(object);
      if (text === undefined || !io.save(text)) throw new Error("host.save takes an object of at most 64 KB");
    },
    load: () => parse(io.load() ?? "null"),
    devices: () => parse(io.devices()),
    read: (id) => parse(io.read(`${id}`)),
    tell: (id, message, body = {}) => io.tell(`${id}`, `${message}`, stringify(body) ?? "null"),
    ask: (question, options = {}) => io.ask(`${question}`, !!(options && options.picture)),
  });
  const page = freeze({
    width: io.width,
    height: io.height,
    rect: (x, y, w, h, color) => io.rect(+x, +y, +w, +h, `${color}`),
    line: (x1, y1, x2, y2, color) => io.line(+x1, +y1, +x2, +y2, `${color}`),
    text: (x, y, size, color, text) => io.text(+x, +y, +size, `${color}`, `${text}`),
    button: (name, x, y, w, h, lit = false, label = name) => io.button(`${name}`, +x, +y, +w, +h, !!lit, `${label}`),
  });
  return {
    begun: () => {
      if (!app || typeof app.draw !== "function" || typeof app.press !== "function") {
        throw new Error("the script must set app = { draw(c) {}, press(name) {} }");
      }
    },
    draw: () => void app.draw(page),
    press: (name) => void app.press(name),
    type: (text) => void (typeof app.type === "function" && app.type(text)),
    turn: () => void (typeof app.turn === "function" && app.turn()),
    answer: (text) => {
      if (typeof app.answer !== "function") throw new Error("app.answer is missing, and host.ask was used");
      app.answer(text ?? null);
    },
  };
}
