app = (function () {
  const command = "thermostat/set-target-temperature";
  const opened = host.now();
  const rooms = host.devices().filter(d => d.kind === "THERMOSTAT" || d.takes.includes(command))
    .map(d => ({device:d, history:[], pending:null, message:""}));
  let index = 0, sampled = -1000;
  const white="#eef5fc", gray="#a4b6ca", mint="#54e5c9", orange="#ffad68";
  const panel="#172534", grid="#304354";
  const ascii = s => s.replace(/[^ -~]/g,"?");
  const clip = (s,n) => s.length <= n ? s : s.slice(0,n-3)+"...";
  const fmt = v => String(Math.round(v*10)/10);
  function valid(t) {
    return t && Number.isFinite(t.value) && ["CELSIUS","FAHRENHEIT"].includes(t.scale);
  }
  function convert(t,scale) {
    if (t.scale === scale) return t.value;
    return scale === "CELSIUS" ? (t.value-32)*5/9 : t.value*9/5+32;
  }
  function sample() {
    const now = host.now();
    if (now-sampled < 1000 && now-opened >= 3000) return;
    sampled = now;
    for (const r of rooms) {
      const state = host.read(r.device.id) || {};
      const target = state["thermostat/target-setpoint"];
      const temp = state["temperature-sensor/temperature"];
      r.target = valid(target) ? target : null;
      r.temp = valid(temp) ? temp : null;
      if (r.pending && target && target.value === r.pending.value && target.scale === r.pending.scale) {
        r.pending = null;
        r.message = "";
      }
      if (r.pending && now-r.sent >= 60000) {
        r.pending = null;
        r.message = "Change unconfirmed";
        r.until = now+10000;
      }
      if (now >= r.until) r.message = "";
      // Store changes only. Thin older timestamps on very long runs.
      const h = r.history;
      const value = r.temp ? convert(temp,"CELSIUS") : null;
      if (!h.length || h[h.length-1].value !== value) {
        h.push({time:now-opened,value});
        if (h.length > 144) r.history = h.filter((p,i)=>i>=96 || i%2===0);
      }
    }
  }
  sample();
  function adjust(r,dir) {
    const t = r.pending || r.target;
    if (!t || !r.device.takes.includes(command)) return;
    const f = t.scale === "FAHRENHEIT";
    const value = Math.max(f?45:7,Math.min(f?90:32,t.value+dir*(f?1:0.5)));
    r.until = host.now()+6000;
    if (value === t.value) {
      r.message = dir>0 ? "At maximum" : "At minimum";
      return;
    }
    const request = {value,scale:t.scale};
    const result = host.tell(r.device.id,command,{targetSetpoint:request});
    if (result === "sent") {
      r.pending = request;
      r.sent = host.now();
      r.message = "";
    } else {
      r.message = clip(ascii(result),21);
    }
  }
  function reading(c,x,label,value,unit,color) {
    c.rect(x,72,310,132,panel);
    c.rect(x+18,91,10,10,color);
    c.text(x+39,89,2,white,label);
    const s = value == null ? "--" : fmt(value);
    const size = Math.min(10,Math.floor(224/(6*s.length)));
    const left = x+Math.floor((310-6*size*s.length-(unit?48:0))/2);
    c.text(left,153-Math.floor(3.5*size),size,color,s);
    if (unit) {
      const a = left+6*size*s.length;
      c.rect(a,121,12,12,color);
      c.rect(a+3,124,6,6,panel);
      c.text(a+17,121,4,color,unit);
    }
  }
  function chart(c,r,scale) {
    const elapsed = host.now()-opened;
    const seconds = Math.floor(elapsed/1000);
    const stamp = Math.floor(seconds/60)+"m "+String(seconds%60).padStart(2,"0")+"s";
    c.rect(20,284,632,218,panel);
    c.text(40,302,3,white,"Temperature");
    c.text(632-stamp.length*12,306,2,gray,stamp);
    const h = r.history;
    const vals = h.map(p=>p.value===null ? null : convert({value:p.value,scale:"CELSIUS"},scale));
    const known = vals.filter(v=>v!==null);
    if (!known.length) {
      c.text(40,392,2,gray,"Waiting for a temperature reading");
      return;
    }
    const low = Math.min(...known), high = Math.max(...known);
    const mid = Math.round((low+high)*5)/10;
    const span = Math.max(1,Math.ceil((high-low)*6)/10);
    const y = v => Math.round(403-(v-mid)*54/span);
    const x = ms => 116+Math.round(ms*510/Math.max(1,elapsed));
    for (let i=-1;i<=1;i++) {
      const v = fmt(mid-i*span);
      const row = 403+i*54;
      c.text(102-v.length*12,row-7,2,gray,v);
      c.line(116,row,626,row,grid);
    }
    for (let i=0;i<=4;i++) {
      const a = x(elapsed*i/4);
      c.line(a,349,a,457,grid);
    }
    c.text(116,473,2,gray,"Opened");
    c.text(590,473,2,gray,"Now");
    for (let i=0;i<h.length;i++) {
      if (vals[i]===null) continue;
      const a = x(h[i].time), b = x(h[i+1]?h[i+1].time:elapsed), row = y(vals[i]);
      if (b>a && row<457) c.rect(a,row,b-a,457-row,"#1b4148");
      c.rect(a,row-1,b-a+1,3,mint);
      if (i && vals[i-1]!==null) {
        const prev = y(vals[i-1]);
        c.rect(a-1,Math.min(row,prev),3,Math.abs(row-prev)+1,mint);
      }
      if (i===h.length-1) {
        c.rect(b-6,row-6,13,13,"#23655f");
        c.rect(b-3,row-3,7,7,mint);
      }
    }
  }
  return {
    turn:sample,
    press(name) {
      if (!rooms.length) return;
      if (name==="Next") index=(index+1)%rooms.length;
      if (name==="Warmer" || name==="Cooler") adjust(rooms[index],name==="Warmer"?1:-1);
    },
    draw(c) {
      c.rect(0,0,672,520,"#0c1520");
      const r = rooms[index];
      const many = rooms.length>1;
      // Thermometer
      c.rect(30,15,14,31,mint);
      c.rect(33,18,8,26,"#0c1520");
      c.rect(36,27,2,19,mint);
      c.rect(25,40,24,13,mint);
      c.rect(29,37,16,19,mint);
      const name = r ? ascii(r.device.name) : "Thermostat";
      const width = many?374:584;
      const size = name.length*18<=width ? 3 : 2;
      c.text(64,size===3?25:28,size,white,clip(name,Math.floor(width/(6*size))));
      if (!r) {
        c.rect(20,72,632,132,panel);
        c.text(44,127,3,gray,"No thermostat found");
        return;
      }
      if (many) {
        const pos = (index+1)+"/"+rooms.length;
        c.text(518-pos.length*12,28,2,gray,pos);
        c.button("Next",534,10,118,50,false,"Next >");
      }
      const t = r.pending || r.target;
      const scale = t ? t.scale : r.temp && r.temp.scale;
      const unit = scale && scale[0];
      reading(c,20,"NOW",r.temp && convert(r.temp,scale),unit,mint);
      reading(c,342,r.message || (r.pending?"TARGET  (SENT)":"TARGET"),t && t.value,unit,orange);
      if (t && r.device.takes.includes(command)) {
        c.button("Cooler",20,216,310,56,false,"- Cooler");
        c.button("Warmer",342,216,310,56,false,"+ Warmer");
      } else {
        c.text(40,237,2,gray,t?"Read-only thermostat":"Target unavailable");
      }
      chart(c,r,scale);
    }
  };
})();
