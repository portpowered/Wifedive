var app = (function () {
  const beat = 600, beats = 96, duration = beat * beats;
  const on = "power/turn-on", off = "power/turn-off";
  const dim = "brightness/set-brightness";
  let pending = (host.load() || {}).lights || [];
  let playing = false, start = 0, step = -1, message = "";
  let commands = 0, refused = false;

  function scan() {
    const lights = [];
    for (const d of host.devices()) {
      if (d.kind !== "LIGHT" || !d.takes.includes(on) || !d.takes.includes(off)) continue;
      const s = host.read(d.id);
      const p = s && s["power/power"];
      if (!p || (p.value !== "ON" && p.value !== "OFF")) continue;
      const b = s["brightness/brightness"];
      const level = d.takes.includes(dim) && b && Number.isFinite(b.value) &&
                    b.value >= 0 && b.value <= 100 ? b.value : null;
      lights.push({id:d.id, power:p.value === "ON", level:level});
      if (lights.length === 8) break;
    }
    return lights;
  }
  const opened = host.now();
  const hasLights = host.devices().some(d => d.kind === "LIGHT");
  let ready = scan(), lastScan = opened;

  // Six four-bar phrases. Each row gives the bass and upper chord tones.
  const harmony = [
    [38,57,62,65,69], [34,57,62,65,70], [41,57,60,65,69],
    [36,55,60,64,67], [31,58,62,65,67], [33,57,61,64,67]
  ];
  const bars = [0,1,2,3, 0,1,4,5, 1,3,0,2, 4,1,3,5, 0,1,2,3, 4,5,0,0];
  const melody = [
    [69,0,72,74,0,69,65,0], [65,0,69,0,70,72,69,0],
    [72,0,0,69,65,0,67,69], [67,0,64,67,0,72,0,0],
    [70,0,74,0,77,74,0,70], [69,0,67,64,0,61,64,0]
  ];
  function score() {
    bars.forEach((ch, bar) => {
      const notes = harmony[ch], base = bar * 4 * beat;
      function play(kind, note, eighth) {
        host.sound(kind, note, base + eighth * beat / 2);
      }
      if (bar === 23) {
        play("piano",38,0);
        notes.slice(1).forEach((n,i)=>play("piano",n,i/3));
        play("bell",74,2);
        return;
      }
      for (let i=0; i<8; i++) {
        if (i%2 === 0) {
          play("drum", i%4 ? 42 : 36,i);
          if (i%4 === 0) play("piano",notes[0]+(i ? 12 : 0),i);
        }
        if (i%2 || bar >= 8 && bar < 20)
          play("pluck",notes[[1,2,3,4,2,3,1,2][i]],i);
        const n = melody[ch][i];
        if (n && (bar >= 4 || i%2 === 0))
          play(bar >= 8 && bar < 16 ? "bell" : "piano",n,i);
      }
    });
  }

  function send(light, action, level) {
    return host.tell(light.id, action, action === dim ? {brightness:level} : {}) === "sent";
  }
  function finish(stopped) {
    host.hush();
    playing = false;
    const retry = [];
    for (const l of pending) {
      if (!l.touched) continue;
      const brightnessOK = l.level === null || send(l,dim,l.level);
      const powerOK = send(l,l.power ? on : off);
      if (!brightnessOK || !powerOK) retry.push(l);
    }
    pending = retry;
    host.save({lights:pending});
    message = commands ? "Restore commands sent" :
              refused ? "Light commands refused" : "Music only";
    message = (stopped ? "Stopped" : "Finished") + "  /  " + message;
    ready = scan();
  }
  function cue(index) {
    step = index;
    if (!pending.length) return;
    // One cue per beat plus at most eight initial power-ons and 16 restores.
    const l = pending[index % pending.length];
    const cycle = Math.floor(index / pending.length);
    const first = !l.touched;
    if (first) {
      l.touched = true;
      host.save({lights:pending});
    }
    if (l.level !== null) {
      if (!l.power && first) {
        if (send(l,on)) commands++;
        else refused = true;
      }
      const high = (cycle + index % pending.length) % 2 === 0;
      if (send(l,dim, high ? (index%4 ? 86 : 100) : (index%4 ? 16 : 28))) commands++;
      else refused = true;
    } else {
      if (send(l,(cycle%2 ? l.power : !l.power) ? on : off)) commands++;
      else refused = true;
    }
  }
  function press(name) {
    if (playing || pending.length) {
      if (name === "stop" || name === "restore") finish(true);
      return;
    }
    if (name !== "start") return;
    pending = scan();
    commands = 0;
    refused = false;
    playing = true;
    start = host.now();
    score();
    cue(0);
  }
  function turn() {
    const now = host.now();
    if (!playing) {
      if (now-lastScan >= (now-opened < 2000 ? 100 : 2000)) {
        ready = scan();
        lastScan = now;
      }
      return;
    }
    const i = Math.floor((now-start)/beat);
    if (i >= beats) finish(false);
    else if (i > step) {
      if (!pending.length && hasLights && i <= 4) pending = scan();
      cue(i);
    }
  }

  const bg="#0c1021", white="#f5f4ff", mint="#58f6da", pink="#ff609d";
  function landscape(c,t) {
    const sky = ["#141535","#1c1943","#271c54","#382060","#51246a","#762973","#a13278","#db497c"];
    sky.forEach((color,i)=>c.rect(20,64+i*19,632,19,color));
    for (let i=0;i<65;i++) {
      const x=26+(i*223)%618, y=70+(i*i*17+i*3)%109;
      const color=i%3 ? "#947ecc" : white;
      c.rect(x,y,2,2,color);
      if (i%11===0) {
        c.rect(x-2,y,6,2,color);
        c.rect(x,y-2,2,6,color);
      }
    }
    const sun=["#fff395","#ffdb7d","#ffbd70","#ff996b","#ff786d","#ff567c","#fc398d"];
    for (let i=0;i<60;i++) {
      if (i>23 && i%7<1+Math.floor((i-23)/15)) continue;
      const r=Math.round(Math.sqrt(64*64-(2*i-62)**2));
      c.rect(336-r,88+2*i,r*2,2,sun[Math.floor(i/9)]);
    }
    for (const side of [-1,1]) {
      const peaks=[[0,146],[48,175],[87,158],[139,189],[170,178],[244,209],[316,214]];
      for (let i=1;i<peaks.length;i++) {
        const [a,h]=peaks[i-1], [b,k]=peaks[i];
        for(let j=a;j<b;j+=4) {
          const y=Math.floor(h+(k-h)*(j-a)/(b-a));
          const x=side<0 ? 20+j : 648-j;
          c.rect(x,y,4,216-y,"#302058");
          c.rect(x,y,4,2,"#bc66ce");
        }
      }
    }
    c.rect(20,215,632,79,"#181535");
    for(let i=-7;i<=7;i++) c.line(336+i*15,215,336+i*45,293,"#57308a");
    for(let i=0;i<7;i++) {
      const y=215+Math.floor(79*Math.pow((i+(t%1))/7,2));
      c.rect(20,y,632,1,"#873eaa");
    }
    c.rect(20,214,632,2,pink);
    // Mirrored banks of illuminated columns.
    for(let i=0;i<14;i++) {
      const height= Math.round((14-i)*(.55+.32*Math.sin(i*1.5+t*1.57)+.22*Math.cos(t*6.28)) + 2);
      const color=[mint,"#57caff","#9777ff",pink][Math.floor(i/4)];
      for(const x of [29+i*15,632-i*15]) {
        c.rect(x,284-height*7,11,height*7,"#100f27");
        for(let j=0;j<height;j++) c.rect(x,279-j*7,11,5,color);
      }
    }
  }
  function draw(c) {
    const elapsed = playing ? Math.max(0,Math.min(duration,host.now()-start)) : 0;
    const retry = !playing && pending.length>0;
    c.rect(0,0,672,520,bg);
    [12,23,32,18,9].forEach((h,i)=>c.rect(22+i*7,32-Math.floor(h/2),4,h,mint));
    c.text(70,22,3,white,"LIGHT SHOW");
    const status = retry ? "RESTORE NEEDED" : playing ? "PLAYING" : "READY";
    const accent = retry ? pink : mint;
    c.rect(630-status.length*12,28,8,8,accent);
    c.text(650-status.length*12,25,2,accent,status);
    landscape(c, elapsed/beat);
    c.text(22,316,5,white,"Neon Drift");
    const seconds=Math.ceil((duration-elapsed)/1000);
    c.text(554,322,4,white,"0:"+String(seconds).padStart(2,"0"));
    c.rect(22,370,628,6,"#323654");
    if (elapsed) c.rect(22,370,Math.max(1,Math.floor(628*elapsed/duration)),6,mint);
    const count = playing ? pending.length : ready.length;
    let caption = count ? count+(count===1?" light":" lights")+"  /  100 BPM  /  Auto restore" :
                          "No lights ready  /  Music only";
    if (!count && hasLights && (playing ? step < 4 : host.now()-opened < 2000))
      caption = "Checking lights  /  100 BPM";
    if (retry) caption = "Tap Restore to reset the lights";
    else if (playing && refused) caption = "Some light commands were refused";
    else if (!playing && message) caption = message;
    c.text(22,398,2,retry ? pink : "#c1c3eb",caption);
    c.button(retry?"restore":playing?"stop":"start",20,434,632,66,true,
             retry?"Restore lights":playing?"Stop":"Start show");
  }
  return {draw,press,turn};
})();
