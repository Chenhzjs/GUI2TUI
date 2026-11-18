from pathlib import Path
import json,sys,os,time,hashlib,shutil,subprocess,tempfile
D=Path.cwd();base=D.parent/'action-state-regression-20261111-nibtr_cf';H='/evidence/'+base.name+'/harness';C='gui2tui-controls-155003'
sys.path.insert(0,str(base/'src'));from oracle_v4 import evaluate
def load(p):return json.loads(p.read_bytes())
def save(p,v):p.write_text(json.dumps(v,indent=2,ensure_ascii=False))
def dock(*cmd):return subprocess.check_output(['docker','exec','--user','501',C,*cmd],stderr=subprocess.STDOUT)
def filehash(p):return hashlib.sha256(p.read_bytes()).hexdigest()
sessions=[]
def capture(p,stage):
 rem='/evidence/'+D.name+'/'+p.name
 for k,n,sc in [('AX','AX_OUTPUT','attribute_ax.py'),('X11','X11_OUTPUT','x11_state.py')]:
  dock('sh','-c','. "$1/session.env"; export "$2=$3"; exec /usr/bin/python3 "$4"','ax',rem,n,stage+'-'+k+'.json',H+'/'+sc)
 dock('sh','-c','. "$1/session.env"; exec /usr/bin/python3 "$2" "$3"','screen',rem,H+'/capture_gui.py',rem+'/'+stage+'.png')
 a=load(p/(stage+'-AX.json'));task=load(p/'task.json');anchor=None if stage=='initial' else load(p/'initial-oracle.json')['anchor']
 o=evaluate(task,a,anchor);save(p/(stage+'-oracle.json'),o)
 return a,o
def signature(a):
 return sorted([(x['role'],x['label'],x['showing'],x['checked'],x.get('text'),x.get('description'),tuple((p['role'],p['label']) for p in x['parents'])) for x in a['rows']],key=str)
try:
 ix=0
 for ti in range(3):
  orig=base/f'cases/model/c{ti:03}/model/runs/c000';t=load(orig/'task.json')
  pair=[]
  for arm in ['g2t']:
   ix+=1;p=D/f'case-{ix}';p.mkdir();rem='/evidence/'+D.name+'/'+p.name
   task=dict(t);oldcase=Path(Path('/tmp/g2t-codex-paired').read_text())/('case-'+str([1,4,5][ti]));neutral=load(oldcase/'task.json')['public_workspace']
   task['public_workspace']=neutral;task['launch_argv']=[s.replace(t['public_workspace'],neutral) for s in t['launch_argv']]
   save(p/'task.json',task);dock('mkdir','-p',neutral)
   for asset in (orig/'workspace').iterdir():
    remoteasset=neutral+'/'+asset.name
    
    assert dock('sha256sum',remoteasset).decode().split()[0]==filehash(asset)
   os.link(D/'gui2tui-agent',p/'gui2tui-agent')
   
   ds=str(300000+os.getpid()%50000+ix);test=dock('sh','-c','test ! -e "/tmp/g2t-study-home/c$1"','fresh',ds)
   session=subprocess.Popen(['docker','exec','--user','501',C,'dbus-run-session','--','sh',H+'/session.sh',rem,ds],stdout=(p/'session.log').open('w'),stderr=subprocess.STDOUT);sessions.append((session,p))
   for _ in range(160):
    if (p/'ready.json').exists():break
    assert session.poll() is None;time.sleep(.25)
   assert (p/'ready.json').exists()
   a,o=capture(p,'initial');assert not a['errors'] and o['complete']==(ti==0)
   pair.append((p,arm,a));save(p/'arm.json',arm)
   eq=signature(a)==signature(load(oldcase/'initial-AX.json'))
   save(D/f'pair-{ti}.json',dict(AX_equal=eq,control=str(oldcase)))
   assert eq
   start=time.monotonic()
   result=subprocess.run([sys.executable,str(D/(arm+'.py'))],cwd=p,stdout=(p/'driver.log').open('w'),stderr=subprocess.STDOUT)
   save(p/'timing.json',{'wall_seconds':time.monotonic()-start,'exit':result.returncode})
   capture(p,'final')
   for asset in (orig/'workspace').iterdir():assert dock('sha256sum',neutral+'/'+asset.name).decode().split()[0]==filehash(asset)
   (p/'stop').touch();session.wait(timeout=15)
finally:
 for proc,p in sessions:(p/'stop').touch()
 for proc,p in sessions:proc.wait(timeout=15)
