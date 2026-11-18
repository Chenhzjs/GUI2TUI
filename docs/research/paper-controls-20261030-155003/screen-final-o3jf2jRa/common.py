import copy,json,os,subprocess,tempfile,time
from pathlib import Path
from types import SimpleNamespace
from jev_anything import tui
from jev_anything.native import NativeBridge
D=Path.cwd(); C='gui2tui-controls-155003';remote='/evidence/'+D.parent.name+'/'+D.name
load=lambda p:json.loads(Path(p).read_bytes())
def save(p,x):Path(p).write_text(json.dumps(x,ensure_ascii=False,indent=2))
def log(p,x):
 with open(p,'a') as f:f.write(json.dumps(x,ensure_ascii=False)+'\n')
def decide(step,prompt,images=()):
  (step/'sent.txt').write_text(prompt)
  with (step/'events.jsonl').open('x') as out,(step/'stderr.log').open('x') as err:
   cmd=['codex','exec','-m','gpt-6.2-sol','-c','model_reasoning_effort="medium"','--ignore-user-config','--ignore-rules','--ephemeral','--skip-git-repo-check','--sandbox','read-only','--json','-c','web_search="disabled"']
   for feature in ('shell_tool','unified_exec','apps','in_app_browser','multi_agent','skills','memories'): 
    if feature!='skills':cmd+=['--disable',feature]
   for img in images:cmd+=['--image',str(img)]
   cmd+=['--enable','skip_host_skill_discovery','-o',str(step/'reply.txt'),'-']
   env={k:v for k,v in os.environ.items() if k in ('HOME','PATH','LANG','TMPDIR','HTTPS_PROXY','HTTP_PROXY','ALL_PROXY','NO_PROXY','SSL_CERT_FILE')}
   r=subprocess.run(cmd,input=prompt,text=True,stdout=out,stderr=err,cwd=empty,env=env,timeout=max(1,deadline-time.monotonic()))
  if r.returncode:raise RuntimeError('Codex CLI exited '+str(r.returncode))
  events=[json.loads(l) for l in (step/'events.jsonl').read_text().splitlines() if l.strip()]
  for e in events:
   if e.get('item',{}).get('type') in ('command_execution','mcp_tool_call','web_search','file_change'):raise RuntimeError('Non-G2T tool attempted')
  raw=(step/'reply.txt').read_text().strip();plan=json.loads(raw);log('choices.jsonl',dict(step=int(step.name[-2:]),plan=plan,usage=[e.get('usage') for e in events if e.get('usage')]))
  return raw,plan
def setup(folder,limit):
 global empty,deadline
 empty,deadline=folder,limit
