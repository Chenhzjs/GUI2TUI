"""Independent public-AX predicates; consumes no G2T or model output."""
import json
import os
from pathlib import Path

root = Path(os.environ['CASE_ROOT'])
task = json.loads((root / 'task.json').read_text())
stem = os.environ['ORACLE_STEM']
snapshot = json.loads((root / (stem + '-AX.json')).read_text())
rows = snapshot['rows']
kind = task['oracle']
report = {'task': task['id'], 'source': 'independent read-only public AX',
          'complete': None, 'read_errors': len(snapshot['errors']),
          'application_registered': snapshot['application_registered']}

if not snapshot['application_registered']:
    report['reason'] = 'Application unavailable'
elif kind == 'document_exact':
    anchor = root / 'text-anchor.json'
    if stem == 'before':
        matches = [n for n in rows if n.get('editable') and n.get('showing')
                   and n.get('text') == task.get('initial_public_text', task['initial_text'])]
        with anchor.open('x') as stream:
            json.dump({'path': matches[0]['path'] if len(matches) == 1 else None}, stream)
    path = json.loads(anchor.read_text())['path']
    matches = [n for n in rows if n['path'] == path]
    if len(matches) == 1:
        report.update(complete=matches[0].get('text') == task['literals'][0],
                      initial_exact_path=path, current_text=matches[0].get('text'))
    else:
        report['reason'] = 'Initial public text identity missing or ambiguous'
elif kind == 'toggle':
    matches = [n for n in rows if n.get('label') in task['oracle_labels']
               and n['role'] in ('menu item', 'check menu item', 'check box')
               and ('oracle_role' not in task or n['role'] == task['oracle_role'])]
    unchanged = (any(n.get('showing') and n.get('editable')
                     and n.get('text') == task.get('initial_public_text', task['initial_text']) for n in rows)
                 if task['editor'] else any(n.get('showing') and n['role'] == 'frame'
                     and 'initial-image.png' in (n.get('label') or '') for n in rows))
    report['target_matches'] = len(matches)
    report['original_content_preserved'] = unchanged
    if len(matches) == 1:
        report.update(checked=matches[0]['checked'],
                      complete=matches[0]['checked'] == task['desired_checked'] and unchanged)
    else:
        report['reason'] = 'Public named option missing or ambiguous'
elif kind == 'close_b':
    texts = [n.get('text') for n in rows if n.get('editable')]
    a, b = task['assets']['report-a.txt'], task['assets']['report-b.txt']
    frames = [n for n in rows if n['role'] == 'frame' and n.get('showing')]
    report.update(a_present=a in texts, b_present=b in texts,
                  complete=a in texts and b not in texts and any(
                      'report-a.txt' in (n.get('label') or '') for n in frames))
    if snapshot['errors']:
        report.update(complete=None, reason='Cannot prove document absence with failed public reads')

with (root / (stem + '-oracle.json')).open('x') as stream:
    json.dump(report, stream, ensure_ascii=False, indent=2)
print(json.dumps(report, ensure_ascii=False))
