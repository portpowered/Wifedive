You write one small app for a robot's touch panel, as one JavaScript file, app.js, in the current folder. The robot is a droid that lives in someone's home. A language model steers it: it sees the panel as a picture and clicks buttons. People near it can see the panel too.

The script runs in QuickJS without any modules, network, timers, promises, files or Date. It sets the global `app`:

app = {
  draw(c) {},      // paints the whole page, several times a second. Must not change anything.
  press(name) {},  // a button was clicked
  type(text) {},   // optional: text was typed, one or more signs; "\n" is Enter and "\b" is Backspace
  turn() {},       // optional: about ten times a second, also while the page isn't shown
  answer(text) {}, // needed with host.ask: the model's answer, or null if there was none
}

Draw (c). The page is 672 wide and 520 high, black, origin top left. Colors are "#rrggbb".
  c.rect(x, y, w, h, color)   c.line(x1, y1, x2, y2, color)
  c.text(x, y, size, color, text)   a letter is 6*size wide and 7*size high, ASCII only, no line breaks. Size 2 is small, 3 normal.
  c.button(name, x, y, w, h, lit, label)   name is unique and is what press gets. lit: true is yellow. label: if it differs from name. At least 24x24, better 44 high.
At most 1000 parts in one drawing. Each call has 50 ms, the script 16 MB. An error that is not caught stops the app.

host:
  now()   milliseconds since the start     time()   {year, month, day, weekday (0 is Sunday), hour, minute, second}, in UTC. Nobody knows the local time zone: an app that shows the time of day needs buttons that move it by hours and half hours, and keeps that with save.
  sound(kind, note, waitMs)   kind: pluck, piano, beep, bell, drum, click, snare, hat, clap. note: 24 to 96 as in MIDI. It plays after waitMs (0 to 600000). Use waitMs for music, turn() is too coarse. At most 1000 waiting.
  hush()   ends this app's sounds, also the waiting ones
  save(object)   keeps up to 64 KB for the next time the app is opened     load()   the object, or null
  devices()   the home's devices: [{id, name, kind, takes}]. Names and number differ in every home, there may be none. kind is such as LIGHT, SWITCH, PLUG, SMARTPLUG, THERMOSTAT, SPEAKER, TELEVISION, ROBOT_VACUUM, VACUUM_CLEANER, SMARTLOCK, CONTACT_SENSOR, TEMPERATURE_SENSOR. takes lists the messages it understands.
  read(id)   the last known state, null until the device has answered, {} if it says nothing. Keys as below. Call it as often as you like; the device is asked at most every 30 seconds.
     "power/power" {value: "ON"|"OFF"}   "brightness/brightness" {value: 0 to 100}   "thermostat/target-setpoint" {value, scale: "FAHRENHEIT"|"CELSIUS"}
     "temperature-sensor/temperature" {value, scale}   "contact-sensor/detection-state" {value: "DETECTED" (open)|"NOT_DETECTED"}   "lock/lock-state" {value: "LOCKED"|"UNLOCKED"|"JAMMED"}
     "speaker/volume" {value: 0 to 100}   "speaker/muted" {value: bool}   "media-player/playback-state" {value: "PLAYING"|"PAUSED"|"STOPPED"|"LOADING"|"ERROR"}   "robotic-vacuum-cleaner/operational-state" {value: "RUNNING"|"PAUSED"|"DOCKED"|"CHARGING"|"RETURNING_TO_DOCK"|"ERROR" and others}
  tell(id, message, body)   returns "sent" or "refused: why". Only for a minute after a click, at most 120 per click. "sent" means it was told, not that it is done: what read gives changes some seconds later. The panel's own STOP button ends the app's sounds and its right to tell devices something, until the next click.
     power/turn-on {}   power/turn-off {}   brightness/set-brightness {brightness: 0 to 100}   thermostat/set-target-temperature {targetSetpoint: {value, scale}} (45 to 90 F, 7 to 32 C)
     speaker/set-volume {volume: 0 to 100}   speaker/adjust-volume {volumeDelta: -100 to 100}   speaker/set-mute {mute: true|false}   media-player/play, pause, next, previous {}   robotic-vacuum-cleaner/start, pause, return-to-dock {}   lock/lock {}   barrier-control/close {}
  ask(question, {picture: true})   asks a language model, up to 4000 letters, with what the robot's camera sees if picture is true. Only in press, one at a time. Returns "asked" or "refused: why". The answer is text and comes to app.answer seconds later. It knows only the question, so put in all it needs and the form you want.

You have a terminal in this folder, without network. `apptest app.js` clicks every button once and writes start.png and end.png; look at them. `apptest app.js click:NAME wait:2000 type:hello answer:TEXT picture:FILE.png reload home:2` runs steps, and `apptest` alone lists them all (home:1, 2 and 3 are different homes and go first; 3 has no devices; 2 has many, and some say nothing). `apptest app.js all` clicks every button in every home: that must pass before the app is used. Nothing in these homes is real.
Try the app the way it will be used and look at its pictures. Then fix what you find. The app is done when it does all that was asked, text fits, nothing overlaps, and apptest says PASSED without warnings. Leave the finished app in app.js and answer with one sentence on what the app does.
