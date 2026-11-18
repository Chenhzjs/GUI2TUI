import hashlib,json,tiktoken
from pathlib import Path
D=Path(__file__).resolve().parent
case=D.parent/'case-3'
enc=tiktoken.get_encoding('o200k_base')
def wire(v):return json.dumps(v,ensure_ascii=False,separators=(',',':'))
rows=[];prev=''
for p in sorted(case.glob('step-*')):
    msgs=json.loads((p/'messages.json').read_text());sent=(p/'sent.txt').read_text()
    joins=['\n\n'+m['role'].upper()+'\n'+m['content'] for m in msgs]
    leader=sent[:-sum(len(j) for j in joins)];assert leader+''.join(joins)==sent
    spans=[]
    def add(label,s):spans.append((label,s))
    add('prompt',leader+''.join(joins[:2]))
    add('history',''.join(joins[2:-1]))
    content=msgs[-1]['content'];packet=json.loads(content)
    view=packet.get('view_set') or packet['initial_state']['tui_view']
    fields=[]
    for key,kind in [('text','screen'),('visible_bindings','refs'),('feedback_refs','refs')]:
        if key not in view:continue
        part=wire(key)+':'+wire(view[key])
        assert content.count(part)==1
        fields.append((content.index(part),part,kind))
    add('other',joins[-1][:-len(content)])
    idx=0
    for start,part,kind in sorted(fields):
        add('other',content[idx:start]);add(kind,part);idx=start+len(part)
    add('other',content[idx:]);prefix='';counts={};n=0
    for k,s in spans:
        prefix+=s;new=len(enc.encode_ordinary(prefix));counts[k]=counts.get(k,0)+new-n;n=new
    assert prefix==sent and sent.startswith(prev)
    usage=[e['usage'] for l in (p/'events.jsonl').read_text().splitlines() if 'usage' in (e:=json.loads(l))];assert len(usage)==1
    u=usage[0];i=u['input_tokens'];h=u['cached_input_tokens']
    rows.append(dict(step=p.name,stdin=n,parts=counts,input=i,cached=h,miss=i-h,residual=i-n,prior_stdin=len(enc.encode_ordinary(prev)),prior_bytes=len(prev.encode()),previous_total_minus_hits=rows[-1]['input']-h if rows else None,sha256=hashlib.sha256(sent.encode()).hexdigest()))
    prev=sent
print(json.dumps(rows,indent=2))
