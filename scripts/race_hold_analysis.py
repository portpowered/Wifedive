"""python hold_analysis.py OUT.json RUN_DIR...   each RUN_DIR has report.json and state.json"""
import json, sys, statistics as st, random
from pathlib import Path
rows, skipped = [], 0
for d in map(Path, sys.argv[2:]):
    rep, state = json.loads((d/'report.json').read_text()), json.loads((d/'state.json').read_text())
    items = state['items'] if 'items' in state else state['state']['items']
    t = lambda k: sorted(i['created']*1000 for i in items if i['kind'] == k)
    raw, res, rsn = t('command'), t('command_result'), t('reasoning')
    cmd = [c for i, c in enumerate(raw) if i == 0 or c - raw[i-1] > 1]  # a move and its click share a stamp
    hits = rep['held']['hits']
    # this clock minus the server's: the shift that lines the hits up best with the commands
    near = lambda x: min((x-c for c in cmd), key=abs)
    off = min((hits[len(hits)//2]['pointer_at']-c for c in cmd), key=lambda o: st.mean(min(abs(near(h['pointer_at']-o)), 200) for h in hits))
    off += st.median(near(h['pointer_at']-off) for h in hits)
    for h in hits:
        i = min(range(len(cmd)), key=lambda i: abs(h['pointer_at']-off-cmd[i]))
        if i+1 >= len(cmd) or abs(h['pointer_at']-off-cmd[i]) > 150: skipped += 1; continue
        c, n = cmd[i], cmd[i+1]
        rs = [r for r in rsn if c+.1 < r <= n+.01]; rr = [r for r in res if c <= r <= n]
        rows.append(dict(run=d.name, held=h['held'], ms=h['hold_ms'], steps=len(rs), cycle=n-c, first_reason=rs[0]-c if rs else None,
            deliver=h['pointer_at']-off-c, sent=h['sent_at'] and h['sent_at']-h['hit_at'], shown=h['shown_at'] and h['shown_at']-h['hit_at'],
            sent_after_cmd=h['sent_at'] and h['sent_at']-off-c, done_after_cmd=h['done_at'] and h['done_at']-off-c,
            res_first=rr[0]-c if rr else None, res_last=rr[-1]-c if rr else None, n_res=len(rr), seq=len(rows)))
Path(sys.argv[1]).write_text(json.dumps(rows))
med = lambda v: round(st.median(v), 1) if v else None
runs = sorted({r['run'] for r in rows}); arms = sorted({(r['held'], round(r['ms'])) for r in rows})
pick = lambda a, rs: [r for r in rs if (r['held'], round(r['ms'])) == a]
share = lambda v: sum(r['steps']==1 for r in v)/len(v) if v else float('nan')
v_by = {b: {x: [r for r in pick(b, rows) if r['run']==x] for x in runs} for b in arms}
print('hits', len(rows), 'unmatched', skipped, 'steps', {k: sum(r['steps']==k for r in rows) for k in range(5)})
for a in arms:
    v = pick(a, rows); one = [r for r in v if r['steps']==1]; two = [r for r in v if r['steps']==2]
    boots = []
    for _ in range(2000):
        boots.append(share([r for x in random.choices(runs, k=len(runs)) for r in v_by[a][x]]))
    boots.sort()
    print(a, 'n', len(v), 'one-step', round(100*share(v),1), '%% range %.0f-%.0f' % (100*boots[50], 100*boots[1949]), 'cycle med', med([r['cycle'] for r in v]),
        'one', med([r['cycle'] for r in one]), 'two', med([r['cycle'] for r in two]), 'first step', med([r['first_reason'] for r in two]),
        'sent after hit', med([r['sent'] for r in v if r['sent'] is not None]), 'results at', med([r['res_first'] for r in v if r['res_first'] is not None]), med([r['res_last'] for r in v if r['res_last'] is not None]),
        'per run', [round(100*share(v_by[a][x])) for x in runs])
base = [r for r in pick(arms[0], rows) if r['res_last'] is not None]
for lo, hi in ((0,15),(15,30),(30,60),(60,999)):
    v = [r for r in base if lo <= r['res_last'] < hi]
    print('hold nothing, last result', lo, hi, 'n', len(v), 'one-step', round(100*share(v),1), 'command delivery', med([r['deliver'] for r in v]), 'click done->result stamp', med([r['res_last']-r['done_after_cmd'] for r in v if r['done_after_cmd'] is not None]))
share_of = lambda a, rs: share([r for x in rs for r in v_by[a][x]])
for a in arms[1:]:
    d = sorted(share_of(a, rs) - share_of(arms[0], rs) for rs in (random.choices(runs, k=len(runs)) for _ in range(4000)))
    c = sorted(st.median([r['cycle'] for x in rs for r in v_by[a][x]]) - st.median([r['cycle'] for x in rs for r in v_by[arms[0]][x]]) for rs in (random.choices(runs, k=len(runs)) for _ in range(2000)))
    print(a, 'against', arms[0], 'one-step points %.1f (%.1f to %.1f)' % (100*(share_of(a, runs)-share_of(arms[0], runs)), 100*d[100], 100*d[3899]),
        'median cycle ms %.1f (%.1f to %.1f)' % (st.median([r['cycle'] for r in pick(a, rows)])-st.median([r['cycle'] for r in pick(arms[0], rows)]), c[50], c[1949]))
