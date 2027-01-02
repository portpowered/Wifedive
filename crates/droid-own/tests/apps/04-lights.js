app = (() => {
  const ON = "power/turn-on", OFF = "power/turn-off", DIM = "brightness/set-brightness";
  const bg = "#101620", panel = "#1c2736", white = "#f1f6ff", muted = "#a5b7cc";
  const gold = "#ffcf52", cyan = "#78dbdf";
  const lights = host.devices().filter(d => d.kind === "LIGHT");
  const pages = Math.ceil(lights.length / 4);
  let page = 0, editing = -1, digits = "", notice = "", expires = 0;
  const pending = new Map();
  const clean = s => String(s).replace(/[^ -~]/g, "?").trim();
  const clip = (s,n) => s.length > n ? s.slice(0,n-3)+"..." : s;
  const name = i => clean(lights[i].name) || "Light " + (i+1);
  const can = (i,msg) => lights[i].takes.includes(msg);

  function read(i) {
    const state = host.read(lights[i].id) || {};
    const power = state["power/power"]?.value;
    const value = state["brightness/brightness"]?.value;
    return {power, level: Number.isFinite(value) ? Math.round(value) : null};
  }

  function flash(s) {
    notice = s;
    expires = host.now() + 5000;
  }

  function send(i,msg,value) {
    if (!can(i,msg)) return "Unsupported";
    const result = host.tell(lights[i].id,msg,msg === DIM ? {brightness:value} : {});
    if (result === "sent" && msg === DIM)
      pending.set(i,{value,until:host.now()+30000});
    return result;
  }

  function setLevel(i,value) {
    const result = send(i,DIM,value);
    flash(result === "sent" ? "Sent " + value + "% to " + name(i) : clean(result));
  }

  function bulb(c,x,y,color) {
    for (const [dy,w,h] of [[0,10,2],[2,16,3],[5,20,4],[9,22,7],[16,18,4],[20,14,3],[23,10,3],[29,10,2],[33,6,2]])
      c.rect(x-w/2,y+dy,w,h,color);
    c.rect(x-6,y+8,3,6,panel);
  }

  function title(c,x,y,s,width) {
    if (s.length*18 <= width) c.text(x,y+9,3,white,s);
    else {
      const n = Math.floor(width/12);
      let split = s.length <= n ? s.length : s.lastIndexOf(" ",n);
      if (split < n/2) split = n;
      c.text(x,y+(s.length<=n?12:1),2,white,s.slice(0,split));
      if (s.length>split) c.text(x,y+22,2,white,clip(s.slice(split).trim(),n));
    }
  }

  function row(c,i,y,state) {
    const {power,level} = state;
    const on = power === "ON", off = power === "OFF";
    const color = on ? gold : off ? muted : cyan;
    c.rect(14,y,644,86,panel);
    c.rect(14,y,4,86,on ? gold : "#39495c");
    bulb(c,36,y+24,color);
    title(c,54,y+7,name(i),240);
    c.text(54,y+56,2,color,on ? "ON" : off ? "OFF" : "UNKNOWN");
    if (can(i,DIM)) {
      const p = pending.get(i);
      const target = p && p.until>host.now() && p.value!==level ? p.value : null;
      if (target!==null) c.text(159,y+56,2,cyan,"Sent "+target+"%");
      if (level!==null || target!==null) {
        c.button("minus"+i,298,y+12,46,48,false,"-");
        c.button("plus"+i,442,y+12,46,48,false,"+");
      }
      c.button("level"+i,350,y+12,86,48,false,level===null?"Set":level+"%");
      c.rect(298,y+68,190,5,"#39495c");
      if (level>0) c.rect(298,y+68,Math.round(1.9*level),5,on?gold:muted);
    } else c.text(327,y+36,2,muted,"Power only");
    if (can(i,ON)) c.button("on"+i,506,y+16,66,54,on,"On");
    if (can(i,OFF)) c.button("off"+i,578,y+16,70,54,false,"Off");
  }

  function editor(c) {
    title(c,22,16,name(editing),488);
    c.button("cancel",526,12,126,50,false,"Back");
    c.rect(20,80,632,86,panel);
    c.text(38,98,3,white,"Brightness");
    c.text(38,134,2,muted,"Enter 0 to 100");
    const level = read(editing).level;
    c.text(488,105,5,digits?gold:muted,(digits || (level===null?"--":level))+"%");
    for (let k=0;k<12;k++) {
      const label = "123456789<0C"[k];
      c.button("key"+k,20+k%3*135,182+Math.floor(k/3)*82,124,72,false,label);
    }
    [25,50,100].forEach((v,k)=>c.button("preset"+v,436,182+k*82,216,72,false,v+"%"));
    if (digits) c.button("apply",436,428,216,72,true,"Apply");
  }

  function draw(c) {
    c.rect(0,0,672,520,bg);
    if (editing>=0) return editor(c);
    const states = lights.map((_,i)=>read(i));
    const count = states.filter(s=>s.power==="ON").length;
    const unknown = states.filter(s=>!["ON","OFF"].includes(s.power)).length;
    c.text(18,23,4,white,"Lights");
    if (!lights.length) {
      bulb(c,336,204,muted);
      c.text(201,263,3,white,"No lights found");
      return;
    }
    c.text(192,20,3,gold,count+" on");
    c.text(192,48,2,muted,lights.length+" total"+(unknown?" / "+unknown+" unknown":""));
    if (lights.some(d=>d.takes.includes(OFF))) c.button("allOff",488,12,170,54,false,"All off");
    const start = page*4;
    for (let i=start;i<Math.min(start+4,lights.length);i++)
      row(c,i,78+(i-start)*93,states[i]);
    const active = host.now()<expires;
    if (pages>1) {
      if (page>0) c.button("prev",360,456,94,52,false,"Prev");
      c.text(470,475,2,white,(page+1)+" / "+pages);
      if (page+1<pages) c.button("next",564,456,94,52,false,"Next");
    }
    const hint = lights.some(d=>d.takes.includes(DIM)) ? "Tap % to set brightness" : "";
    const message = active ? notice : hint;
    if (message) c.text(18,475,2,active?cyan:muted,clip(message,pages>1?28:53));
  }

  function input(ch) {
    if (ch==="C") digits="";
    else if (ch==="<" || ch==="\b") digits=digits.slice(0,-1);
    else if (ch==="\n" && digits) {
      setLevel(editing,Number(digits));
      editing=-1;
    } else if (/^[0-9]$/.test(ch) && Number(digits+ch)<=100)
      digits=String(Number(digits+ch));
  }

  function press(key) {
    if (editing>=0) {
      if (key==="cancel") editing=-1;
      else if (key==="apply") input("\n");
      else if (key.startsWith("key")) input("123456789<0C"[Number(key.slice(3))]);
      else if (key.startsWith("preset")) {
        digits=key.slice(6);
        input("\n");
      }
      return;
    }
    if (key==="next" || key==="prev") {
      page=Math.max(0,Math.min(pages-1,page+(key==="next"?1:-1)));
      expires=0;
      return;
    }
    if (key==="allOff") {
      let sent=0, attempts=0;
      for (let i=0;i<lights.length && attempts<120;i++) {
        if (!can(i,OFF)) continue;
        attempts++;
        if (send(i,OFF)==="sent") sent++;
      }
      flash("Off sent to "+sent+"/"+lights.length+" lights");
      return;
    }
    const match=/^(on|off|level|minus|plus)(\d+)$/.exec(key);
    if (!match) return;
    const action=match[1], i=Number(match[2]);
    if (!lights[i]) return;
    if (action==="on" || action==="off") {
      const result=send(i,action==="on"?ON:OFF);
      flash(result==="sent" ? action.toUpperCase()+" sent to "+name(i) : clean(result));
    } else if (action==="level") {
      editing=i;
      digits="";
      expires=0;
    } else {
      const p=pending.get(i);
      const base=p && p.until>host.now()?p.value:read(i).level;
      if (base!==null) setLevel(i,Math.max(0,Math.min(100,base+(action==="plus"?10:-10))));
    }
  }

  return {draw,press,type(text){for (const ch of text) if (editing>=0) input(ch);}};
})();
