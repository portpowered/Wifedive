var app = (function () {
  const bg = "#0c141f", panel = "#152332", white = "#f2f6fc";
  const muted = "#a6bbcf", mint = "#60ebbd", coral = "#ff9379";
  const blue = "#7dccff", amber = "#ffcf76";
  let devices = [], groups = [], page = 0, pages = 1, last = 0;

  const opened = host.now();
  let loading = false;

  function clean(s) {
    return String(s).replace(/[^ -~]/g, "?").trim();
  }
  function fit(s, n) {
    return s.length <= n ? s : s.slice(0,n-8) + "..." + s.slice(-5);
  }
  function degree(v) {
    return Math.round(v.value*10)/10 + (v.scale === "CELSIUS" ? " C" :
      v.scale === "FAHRENHEIT" ? " F" : "");
  }
  function refresh() {
    last = host.now();
    devices = host.devices();
    const alerts = [], safe = [], on = [], temps = [], missing = [];
    let pending = 0;
    for (const d of devices) {
      const state = host.read(d.id);
      if (state == null) pending++;
      const s = state || {};
      const name = clean(d.name) || clean(d.kind);
      const value = k => s[k] && s[k].value;
      const contact = value("contact-sensor/detection-state");
      const lock = value("lock/lock-state");
      const power = value("power/power");
      const light = value("brightness/brightness");
      const media = value("media-player/playback-state");
      const vac = value("robotic-vacuum-cleaner/operational-state");
      const temp = s["temperature-sensor/temperature"];
      const target = s["thermostat/target-setpoint"];
      if (contact === "DETECTED") alerts.push([name,"OPEN"]);
      if (contact === "NOT_DETECTED") safe.push([name,"Closed", muted]);
      if (lock === "UNLOCKED") alerts.push([name,"UNLOCKED"]);
      if (lock === "LOCKED") safe.push([name,"Locked", muted]);

      const running = ["RUNNING","CLEANING","RETURNING","RETURNING_TO_DOCK","IN_OPERATION"].includes(vac);
      if (power === "ON" || media === "PLAYING" || running) {
        let detail = "ON";
        if (typeof light === "number") detail = light + "%";
        if (media === "PLAYING") detail = "Playing";
        if (running) detail = vac.indexOf("RETURN") === 0 ? "Returning" : "Running";
        on.push([name, detail]);
      }
      if (temp && Number.isFinite(temp.value)) {
        temps.push([name,degree(temp),blue,target && Number.isFinite(target.value) ?
          "Set " + degree(target) : ""]);
      } else if (target && Number.isFinite(target.value)) {
        temps.push([name,"Set " + degree(target), muted]);
      }
      if ((!power && !media && !vac && !contact && !lock && !temp && !target) ||
          (d.kind === "SMARTLOCK" && !lock) || (d.kind === "CONTACT_SENSOR" && !contact) ||
          (d.kind === "TEMPERATURE_SENSOR" && !temp)) missing.push([name,"No data"]);
    }
    loading = pending > 0 && last-opened < 1500;
    groups = [
      ["Access",alerts.concat(safe),alerts.length ? alerts.length+" open / unlocked" :
        safe.length ? "Closed / locked" : "",alerts.length ? coral : mint,"No access readings"],
      ["On now",on,String(on.length),mint,"Nothing reported on"],
      ["Temperature",temps,"",blue,"No temperature readings"]
    ];
    if (missing.length) groups.push(["Unknown",missing,String(missing.length),amber,""]);
    // Keep every category visible when a large home needs multiple pages.
    const limits = groups.map(g => Math.max(1,g[1].length));
    const maxRows = missing.length ? 11 : 13;
    while (limits.reduce((a,b)=>a+b,0) > maxRows) {
      const i = limits.indexOf(Math.max(...limits));
      limits[i]--;
    }
    pages = 1;
    groups.forEach((g,i)=>{
      g.limit = limits[i];
      g.pages = Math.max(1,Math.ceil(g[1].length/g.limit));
      pages = Math.max(pages,g.pages);
    });
    page = Math.min(page,pages-1);
  }

  function draw(c) {
    const text = (x,y,color,s,size=2)=>c.text(x,y,size,color,s);
    const right = (x,y,color,s,size=2)=>text(x-s.length*6*size,y,color,s,size);
    c.rect(0,0,672,520,bg);
    // House with a lit window
    for (let i=0;i<16;i++) c.rect(19+i,28-i,34-2*i,2,mint);
    c.rect(24,30,24,14,mint);
    c.rect(33,33,7,11,bg);
    text(67,19,white,"Home board",3);
    const t = host.time();
    const two = n=>("0"+n).slice(-2);
    right(652,19,white,two(t.hour)+":"+two(t.minute),3);
    if (!devices.length || loading) {
      c.rect(16,60,640,440,panel);
      const title = loading ? "Reading home..." : "No devices connected";
      const subtitle = loading ? "Waiting for device readings" : "Home readings will appear here.";
      text(336-title.length*9,244,white,title,3);
      text(336-subtitle.length*6,286,muted,subtitle);
      return;
    }
    const rows = groups.reduce((n,g)=>n+g.limit,0);
    const available = (pages>1 ? 460 : 516)-58;
    const step = Math.floor((available-groups.length*49)/rows);
    let y = 58;
    for (const g of groups) {
      const [title,list,summary,color,empty] = g;
      const height = 40+step*g.limit;
      c.rect(16,y,640,height,panel);
      c.rect(16,y,5,height,color);
      text(34,y+10,color,title,3);
      right(638,y+14,color,summary);
      c.line(34,y+37,638,y+37,"#304255");
      const start = (page % g.pages)*g.limit;
      for (let j=0;j<g.limit;j++) {
        const row = list[start+j];
        const cy = y+39+Math.floor((j+0.5)*step);
        if (!row) {
          if (!list.length) text(36,cy-7,muted,empty);
          break;
        }
        const [name,status,tint,set] = row;
        const size = step>=34 ? 3 : 2;
        const stat = fit(status,14);
        const extra = set ? fit(set,13) : "";
        const width = 600-stat.length*size*6-(extra ? extra.length*12+24 : 0)-18;
        const ns = name.length*18<=width ? size : 2;
        text(36,cy-Math.floor(ns*3.5),tint===muted ? muted : white,fit(name,Math.floor(width/(6*ns))),ns);
        if (extra) right(614-stat.length*size*6,cy-7,muted,extra);
        right(638,cy-Math.floor(size*3.5),tint || color,stat,size);
      }
      y += height+9;
    }
    if (pages>1) {
      c.button("Prev",16,462,144,48,false,"Prev");
      c.button("Next",512,462,144,48,false,"Next");
      const label = (page+1)+" / "+pages;
      text(336-label.length*6,479,white,label);
    }
  }
  refresh();
  return {draw,press(name) {
    if (name==="Next") page=(page+1)%pages;
    if (name==="Prev") page=(page+pages-1)%pages;
  },turn() { if (loading || host.now()-last>=1000) refresh(); }};
})();
