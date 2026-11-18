"""Independent read-only AX qualification predicates, no model/G2T imports.

An anchor is collected BEFORE the positive-control write. Missing/partial reads
never establish absence or completion. Goal aliases and literals are task data.
"""


def evaluate(task, snapshot, anchor=None):
    result = {'complete': None, 'source': 'independent public AX',
              'reason': None, 'anchor': anchor, 'read_only': True}
    rows = snapshot.get('rows', [])
    if (not snapshot.get('application_registered') or snapshot.get('errors')
            or any(n.get('descendant_coverage') or n.get('selection_unavailable') for n in rows)):
        return {**result, 'reason': 'Unavailable/failed/partial independent AX acquisition'}
    index = {n['path']: n for n in rows}
    if len(index) != len(rows):
        return {**result, 'reason': 'Ambiguous independent AX identity'}
    if anchor is None:
        if task['editor']:
            body = [n for n in rows if n.get('showing') and n.get('editable')
                    and n.get('text') == task.get('initial_public_text', task['initial_text'])]
            if len(body) != 1:
                return {**result, 'reason': 'Initial exact public document missing or ambiguous'}
            owners = {p['path'] for p in body[0].get('parents', []) if p['role'] == 'frame'}
            frames = [n for n in rows if n.get('showing') and n['path'] in owners and n['role'] == 'frame']
            if len(frames) != 1:
                return {**result, 'reason': 'Exact document owning frame missing or ambiguous'}
            anchor = {'frame_path': frames[0]['path'], 'text_path': body[0]['path'],
                      'initial_public_text': body[0]['text']}
        else:
            frames = [n for n in rows if n.get('showing') and n['role'] == 'frame'
                      and 'initial-image.png' in (n.get('label') or '')]
            if len(frames) != 1:
                return {**result, 'reason': 'Initial public image resource identity not exposed'}
            anchor = {'frame_path': frames[0]['path'], 'initial_frame_label': frames[0]['label']}
        if task['oracle'] == 'toggle':
            options = [n for n in rows if n['role'] in ('check menu item', 'check box')
                       and n.get('label') in task['oracle_labels']]
            if len(options) != 1:
                return {**result, 'reason': 'Public checkable option missing or ambiguous'}
            anchor['option_path'] = options[0]['path']
    result['anchor'] = anchor
    frame = index.get(anchor['frame_path'])
    if not frame or not frame.get('showing'):
        return {**result, 'reason': 'Original window no longer observable'}
    if task['editor']:
        body = index.get(anchor['text_path'])
        if not body or 'text' not in body:
            return {**result, 'reason': 'Original public document no longer observable'}
        unchanged = body['text'] == anchor['initial_public_text']
    else:
        unchanged = frame.get('label') == anchor['initial_frame_label']
    if task['oracle'] == 'document_exact':
        result['complete'] = body['text'] == task['literals'][0]
    else:
        option = index.get(anchor['option_path'])
        if not option or type(option.get('checked')) is not bool:
            return {**result, 'reason': 'Original checkable option no longer observable'}
        result['complete'] = option['checked'] == task['desired_checked'] and unchanged
    result['preserved_public_content'] = unchanged
    return result
