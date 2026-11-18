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
from common import decide,setup
class Bridge(NativeBridge):
 def request(self,command,**args):
  r=super().request(command,**args);log('bridge.jsonl',{'command':command,'args':args,'response':r})
  if 'observation' in r:self.obs=r['observation']
  if command=='execute':
   op=next(o for o in self.obs['operations'] if o['id']==args['operation_id']);log('actions.jsonl',dict(step=planner.calls,label=op['label'],name=op.get('name'),receipt=r))
  return r
class Planner:
 budget=SimpleNamespace(max_calls=24)
 calls=0;prev=None
 def plan(self,state):
  self.calls+=1; step=D/f'step-{self.calls:02}';step.mkdir()
  s=tui.cache_order_state(copy.deepcopy(state))
  if self.prev is None:
   self.messages=tui._initial_messages(s,'plain',incremental=True)
   packet={'protocol':tui.CONVERSATION_VERSION,'initial_state':tui._dynamic_state(s)}
  else:packet=tui._state_update(self.prev,s)
  self.messages.append({'role':'user','content':tui._json(tui._encode_payload(packet,'plain'))})
  save(step/'messages.json',self.messages);assert tui.decode_request_state(tui._json({'messages':self.messages}).encode())==s
  prompt='You are the planner for the following G2T conversation. Return the next JSON plan only. Use only the supplied G2T interface.\n\n'+'\n\n'.join(m['role'].upper()+'\n'+m['content'] for m in self.messages)
  raw,plan=decide(step,prompt)
  self.messages.append({'role':'assistant','content':raw});self.prev=s;return plan
empty=tempfile.mkdtemp(prefix='terminal-task-');deadline=time.monotonic()+720
setup(empty,deadline);planner=Planner();bridge=Bridge(['docker','exec','--user','501','-i',C,'sh','-c','. "$1/session.env"; exec "$1/gui2tui-agent" --session desktop --app "$2" --spatial-tui','bridge',remote,load('ready.json')['app_name']],timeout=100)
try:
 result=tui.run_tui(load('task.json')['goal'],bridge,planner,literals=[],max_steps=24,max_actions=8,width=100,height=30)
 save('outcome.json',result)
finally:bridge.close()
