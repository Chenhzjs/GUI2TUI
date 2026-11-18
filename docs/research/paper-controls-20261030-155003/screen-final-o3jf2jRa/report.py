import json
from pathlib import Path
D=Path(__file__).resolve().parent
def read(p): return json.loads(p.read_bytes())
def lines(p): return [json.loads(l) for l in p.read_text().splitlines()] if p.exists() else []
old_dir=Path(read(D/'pair-0.json')['control']).parent
baseline=[x for x in read(old_dir/'results.json') if x['arm']=='g2t']
results=[]
rows=[]
for i,(name,old) in enumerate(zip(['FeatherPad 换行','EOM 全屏','EOM 隐藏工具栏'],baseline),1):
    p=D/f'case-{i}'
    pair=read(D/f'pair-{i-1}.json')
    assert pair['AX_equal'] and Path(pair['control']).name==old['case']
    choices=lines(p/'choices.jsonl')
    usage=[u for step in choices for u in step['usage']]
    inp,hit,out=(sum(u[k] for u in usage) for k in ('input_tokens','cached_input_tokens','output_tokens'))
    times=read(p/'timing.json')
    assert read(p/'initial-oracle.json')['complete']==old['before']
    after=read(p/'final-oracle.json')['complete']
    actions=lines(p/'actions.jsonl')
    steps=sorted(p.glob('step-*'))
    assert len(steps)==len(choices) if times['exit']==0 else len(steps)>=len(choices)
    audits=[]
    for a,b in zip(steps,steps[1:]):
        m,n=read(a/'messages.json'),read(b/'messages.json')
        assert n[:len(m)]==m and n[len(m)]==dict(role='assistant',content=(a/'reply.txt').read_text().strip())
        prior=(a/'sent.txt').read_bytes()
        assert (b/'sent.txt').read_bytes().startswith(prior)
        audits.append(len(prior))
    before=p/'initial-X11.json'; final=p/'final-X11.json'
    fullscreen=[any(w['fullscreen'] for w in read(path)['windows']) for path in [before,final]]
    if i==2 and after: assert fullscreen==[False,True]
    new=dict(driver_exit=times['exit'],requests=len(steps),usage_missing=len(steps)-len(usage),total_input=inp,total_output=out,hits=hit,miss=inp-hit,pct=round(100*hit/inp,1) if inp else None,elapsed=round(times['wall_seconds'],2),after=after,actions=[a['label'] for a in actions],plans=[c['plan'] for c in choices],prefix_bytes=audits,fullscreen=fullscreen)
    results.append(dict(task=old['task'],name=name,old=old,new=new))
    for label,x in [('原版',old),('画面版',new)]:
        rows.append(f"| {name} | {label} | {x['after']} | {len(x['plans'])}/{len(x['actions'])} | {x['elapsed']:.2f} | {x['total_input']:,} | {x['total_output']} | {x['hits']:,} ({x['pct']}%) | {x['miss']:,} |")
(D/'results.json').write_text(json.dumps(results,ensure_ascii=False,indent=2))
report='# TUI 默认输入配对复测\n\n三项各运行一次，gpt-6.2-sol / medium，使用独立桌面会话，逐项检查原始 AX 初态与旧对照一致、素材哈希一致。所有完成判断来自独立 oracle。全屏另外检查 X11 窗口状态。各步使用与旧对照相同的临时 Codex CLI 调用方式，token 数含其自身开销。耗时按模型驱动开始至结束计，不含环境初始化和独立验收。\n\n| 任务 | G2T | 完成 | 请求/GUI 执行 | 秒 | 输入 | 输出 | 缓存命中 | 未命中 |\n|---|---|---|---:|---:|---:|---:|---:|---:|\n'+'\n'.join(rows)+'\n\n每次后续决策均验证上轮消息数组、模型答复及实际发送给 Codex CLI 的上轮文本前缀。缓存命中来自每次调用的 usage。每项的原始输入、答复和 usage 在 case-*/step-*，桥接调用与执行回执在 bridge.jsonl，独立验收在 final-oracle.json。代码身份见 frozen.sha256，旧对照位置见 pair-*.json。\n'
(D/'REPORT.md').write_text(report)
print(report)
for k in ('old','new'):
 print(k,[sum(r[k][m] for r in results) for m in ('total_input','total_output','hits','miss')],sum(len(r[k]['plans']) for r in results))
