# Draws the Skydive panel mockups in docs/superpowers/specs/skydive-part2.
# Usage: python scripts/skydive-panel-mockups.py docs/superpowers/specs/skydive-part2
import sys, math
OUT = sys.argv[1]
INK="#1f1f1f"; MUTED="#6b6b6b"; LINE="#d6d6d6"; FILL="#f4f4f4"; CAM="#e9e9e9"
ACC="#185FA5"; ACCBG="#E6F1FB"; RED="#A32D2D"; REDBG="#FCEBEB"; GREEN="#3B6D11"; ORANGE="#D85A30"

def esc(t): return t.replace("&","&amp;").replace("<","&lt;").replace(">","&gt;")
def rect(x,y,w,h,fill="#fff",stroke=LINE,sw=1,rx=6): return f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{rx}" fill="{fill}" stroke="{stroke}" stroke-width="{sw}"/>'
def text(x,y,t,size=13,fill=INK,weight=400,anchor="start",mono=False):
    fam="ui-monospace,Consolas,monospace" if mono else "system-ui,Segoe UI,sans-serif"
    return f'<text x="{x}" y="{y}" font-family="{fam}" font-size="{size}" fill="{fill}" font-weight="{weight}" text-anchor="{anchor}">{esc(t)}</text>'
def button(x,y,w,h,label,kind="plain",size=12):
    fill,stroke,col={"plain":("#fff",LINE,INK),"on":(ACCBG,ACC,ACC),"danger":(REDBG,RED,RED),"sel":("#fff",ACC,ACC)}[kind]
    sw=2 if kind=="sel" else 1
    return rect(x,y,w,h,fill,stroke,sw)+text(x+w/2,y+h/2+size*0.36,label,size,col,anchor="middle")

MACROS=[("★ ♪ happy","s"),("★ ♪ sad","s"),("★ ♪ alarm","s"),("★ ↝ wiggle","m"),("↝ P","m"),("↝ s-curve","m"),("↝ square","m"),("♪ twinkle","s")]

def right_column(mode, selected=None, filt="All"):
    o=[]; x=650; w=300
    o.append(button(x,12,145,34,"▲ Forward")); o.append(button(x+155,12,145,34,"▼ Back"))
    o.append(button(x,52,145,34,"↶ Left 30°")); o.append(button(x+155,52,145,34,"↷ Right 30°"))
    o.append(button(x,92,145,34,"↻ Turn around")); o.append(button(x+155,92,145,34,"Slow | Normal"))
    o.append(button(x,132,145,34,"■ STOP","danger")); o.append(button(x+155,132,145,34,"⌂ Go home"))
    o.append(f'<line x1="{x}" y1="180" x2="{x+w}" y2="180" stroke="{LINE}"/>')
    o.append(text(x,202,"Macros",13,MUTED))
    o.append(button(x+92,186,64,26,"+ New","on" if mode=="new" else "plain"))
    o.append(button(x+162,186,64,26,"✎ Edit","on" if mode=="edit" else "plain"))
    o.append(button(x+232,186,68,26,"● Rec"))
    tabs=["All","Moves","Sounds","Letters"]; tw=75
    for i,t in enumerate(tabs):
        o.append(button(x+i*tw,220,tw-4,24,t,"on" if t==filt else "plain",11))
    for i,(name,kind) in enumerate(MACROS):
        cx=x+(i%2)*155; cy=252+(i//2)*38
        o.append(button(cx,cy,145,32,name,"sel" if name.endswith(selected or "#") else "plain"))
    o.append(button(x,406,60,26,"◀")); o.append(text(x+150,424,"page 1 of 3 · 21 macros",12,MUTED,anchor="middle")); o.append(button(x+240,406,60,26,"▶"))
    return "".join(o)

def camera():
    return rect(12,12,626,340,CAM,LINE)+text(325,180,"robot camera (live)",14,MUTED,anchor="middle")

def status(t): return f'<line x1="12" y1="540" x2="950" y2="540" stroke="{LINE}"/>'+text(14,560,t,12,MUTED,mono=True)

def move_line():
    o=[rect(12,362,626,104,"#fff",LINE)]
    o.append(text(24,392,"MOVE",12,MUTED))
    o.append(rect(76,374,494,30,FILL,LINE,1,4)+text(86,394,"F0.6 L45 @wiggle ♪happy",13,INK,mono=True))
    o.append(button(578,374,50,30,"Go"))
    o.append(text(24,434,"NOTES",12,MUTED))
    o.append(rect(76,416,494,30,FILL,LINE,1,4)+text(86,436,"C5 E5 G5 C6 /fast",13,INK,mono=True))
    o.append(button(578,416,50,30,"▶"))
    o.append(text(24,490,"MOVE takes moves (F B L R AL AR M W), macros (@name) and sounds (♪name). NOTES plays notes.",12,MUTED))
    return "".join(o)

def path_preview(x,y,w,h):
    o=[rect(x,y,w,h,"#fff",LINE)+text(x+8,y+18,"Preview · top-down · grid 0.1 m",11,MUTED)]
    for i in range(1,6):
        gx=x+i*w/6; o.append(f'<line x1="{gx}" y1="{y+26}" x2="{gx}" y2="{y+h-6}" stroke="#eee"/>')
    for j in range(1,5):
        gy=y+26+j*(h-32)/5; o.append(f'<line x1="{x+4}" y1="{gy}" x2="{x+w-4}" y2="{gy}" stroke="#eee"/>')
    cx=x+w/2; by=y+h-26; ty=y+60
    o.append(f'<line x1="{cx}" y1="{by}" x2="{cx}" y2="{ty}" stroke="{ACC}" stroke-width="4"/>')
    a=math.radians(11*3); r=40
    o.append(f'<path d="M{cx} {ty} L{cx-r*math.sin(a)} {ty-r*math.cos(a)} M{cx} {ty} L{cx+r*math.sin(a)} {ty-r*math.cos(a)}" stroke="{ORANGE}" stroke-width="2" stroke-dasharray="4 3" fill="none"/>')
    o.append(f'<circle cx="{cx}" cy="{by}" r="6" fill="{ACC}"/>')
    o.append(text(cx+12,by+4,"start = end",11,MUTED)); o.append(text(cx+10,ty+30,"10 cm",11,MUTED)); o.append(text(cx+22,ty-18,"twist ±11°",11,MUTED))
    return "".join(o)

def piano_roll(x,y,w,h):
    o=[rect(x,y,w,h,"#fff",LINE)+text(x+8,y+18,"Preview · piano roll",11,MUTED)]
    notes=["C6","B5","A5","G5","F5","E5","D5","C5"]; top=y+28; rh=(h-40)/len(notes)
    for i,n in enumerate(notes):
        ry=top+i*rh; o.append(f'<line x1="{x+30}" y1="{ry+rh}" x2="{x+w-6}" y2="{ry+rh}" stroke="#eee"/>'); o.append(text(x+6,ry+rh-2,n,9,MUTED))
    seq=[("C5",1),("C5",1),("G5",1),("G5",1),("A5",1),("A5",1),("G5",2)]
    cx=x+34; unit=(w-44)/8
    for n,l in seq:
        i=notes.index(n); ry=top+i*rh
        o.append(f'<rect x="{cx+1}" y="{ry+1}" width="{unit*l-3}" height="{rh-2}" rx="2" fill="{ACC}"/>'); cx+=unit*l
    o.append(text(x+w-8,y+h-4,"4 s",10,MUTED,anchor="end"))
    return "".join(o)

def writer(tab, name, body, summary, delete=False, confirm=False, pinned=False):
    o=[rect(12,362,626,170,"#fff",ACC,2)]
    o.append(text(24,386,"Writer",13,ACC,500))
    o.append(button(80,370,70,24,"Moves","on" if tab=="moves" else "plain",11)); o.append(button(152,370,70,24,"Sound","on" if tab=="sound" else "plain",11))
    o.append(text(232,386,"name",12,MUTED)); o.append(rect(266,370,74,24,FILL,LINE,1,4)+text(273,387,name,12,INK,mono=True))
    o.append(button(344,370,48,24,"★ Pin" if pinned else "☆ Pin","on" if pinned else "plain",11))
    o.append(rect(24,402,368,58,FILL,LINE,1,4))
    for i,l in enumerate(body): o.append(text(32,422+i*18,l,12,INK,mono=True))
    o.append(text(24,478,summary,12,GREEN))
    bx=24
    for lab in ["Preview","▶ Try on robot","Save","Cancel"]:
        bw=len(lab)*7+22; o.append(button(bx,490,bw,28,lab)); bx+=bw+6
    if delete:
        lab="Click again to delete" if confirm else "🗑 Delete"
        bw=140 if confirm else 80
        o.append(button(392-bw,462,bw,24,lab,"danger",11))
    o.append(path_preview(400,370,230,154) if tab=="moves" else piano_roll(400,370,230,154))
    return "".join(o)

def svg(body, title):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 962 572" width="962" height="572" role="img"><title>{esc(title)}</title><rect width="962" height="572" fill="#fafafa"/>{body}</svg>\n'

WIGGLE=["M0.2,0,0.5  M0,0.8,0.25  M0,-0.8,0.5","M0,0.8,0.25  M-0.2,0,0.5"]
files={
 "panel-driving.svg":(camera()+right_column("none")+move_line()+status("move #14 running · queued 2.0 s · last done #13 · normal · reaction 0.61 s"),"The robot panel while driving: camera, drive buttons, macro row, one line"),
 "writer-new-moves.svg":(camera()+right_column("new")+writer("moves","wiggle",WIGGLE,"✓ 5 moves · 0.2 m · 2.0 s · ends at start")+status("new macro · queue empty · normal"),"Writer, new move macro wiggle, with path preview"),
 "writer-sound.svg":(camera()+right_column("new")+writer("sound","twinkle",["C5 C5 G5 G5 A5 A5 G5:2 /normal"],"✓ 7 notes · 2.0 s")+status("new macro · queue empty · normal"),"Writer, sound tab, piano roll preview"),
 "writer-edit-delete.svg":(camera()+right_column("edit","wiggle")+writer("moves","wiggle",WIGGLE,"✓ 5 moves · 0.2 m · 2.0 s · ends at start",delete=True,confirm=True,pinned=True)+status("editing wiggle (saved) · second click deletes it"),"Edit mode: saved macro wiggle open, Delete asking for a second click"),
}
for name,(body,title) in files.items():
    open(f"{OUT}/{name}","w",encoding="utf-8",newline="\n").write(svg(body,title))
print("written", len(files))
