"""Independent public-AX full-task predicates, explicitly versioned after v2.

Source labels may have edge whitespace; text/literals never get normalized.
Generic menu roles do not suppress positive Checked evidence. Absence of Checked
on an untyped control does NOT by itself prove a setting disabled.
"""

VERSION = 'gui2tui.independent-AX-oracle.v3'
CHECKABLE_ROLES = ('check menu item', 'check box', 'toggle button', 'radio menu item', 'radio button')
ACTION_ROLES = (*CHECKABLE_ROLES, 'menu item', 'push button', 'button')


def within(node, frame_path):
    return any(p['path'] == frame_path for p in node.get('parents', []))


def option_rows(task, rows, frame_path):
    aliases = {label.strip() for label in task['oracle_labels']}
    matches = [n for n in rows if n['role'] in ACTION_ROLES
               and (n.get('label') or '').strip() in aliases and within(n, frame_path)]
    typed = [n for n in matches if n['role'] in CHECKABLE_ROLES]
    return typed or matches


def evaluate(task, snapshot, anchor=None):
    result = {'version': VERSION, 'complete': None, 'reason': None,
              'anchor': anchor, 'read_only': True, 'source': 'independent public AX'}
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
                return {**result, 'reason': 'Frozen exact public document missing or ambiguous'}
            owners = {p['path'] for p in body[0].get('parents', []) if p['role'] == 'frame'}
            frames = [n for n in rows if n['role'] == 'frame' and n.get('showing') and n['path'] in owners]
            if len(frames) != 1:
                return {**result, 'reason': 'Exact document owning frame missing or ambiguous'}
            anchor = {'frame_path': frames[0]['path'], 'text_path': body[0]['path'],
                      'initial_public_text': body[0]['text']}
        else:
            frames = [n for n in rows if n['role'] == 'frame' and n.get('showing')
                      and 'initial-image.png' in (n.get('label') or '')]
            if len(frames) != 1:
                return {**result, 'reason': 'Original public image resource identity missing or ambiguous'}
            anchor = {'frame_path': frames[0]['path'], 'initial_frame_label': frames[0]['label']}
        if task['oracle'] == 'toggle':
            options = option_rows(task, rows, anchor['frame_path'])
            anchor['option_paths'] = [n['path'] for n in options]
            anchor['initial_checked_paths'] = [n['path'] for n in options if n.get('checked') is True]
            feature_role = {'toolbar': 'tool bar', 'status': 'status bar'}.get(task['feature'])
            surfaces = [n for n in rows if n['role'] == feature_role and within(n, anchor['frame_path'])]
            anchor['surface_role'] = feature_role
            anchor['surface_was_exposed'] = bool(surfaces)
    result['anchor'] = anchor
    frame = index.get(anchor['frame_path'])
    if not frame or not frame.get('showing'):
        return {**result, 'reason': 'Original owning window unavailable'}
    if task['editor']:
        body = index.get(anchor['text_path'])
        if not body or 'text' not in body:
            return {**result, 'reason': 'Original exact public document unavailable'}
        unchanged = body['text'] == anchor['initial_public_text']
    else:
        unchanged = frame.get('label') == anchor['initial_frame_label']
    result['preserved_public_content'] = unchanged
    if task['oracle'] == 'document_exact':
        result['complete'] = body['text'] == task['literals'][0]
        result['proof'] = 'Exact public Text equals requested literal, including all whitespace'
        return result
    if not unchanged:
        return {**result, 'complete': False, 'reason': 'Required original public content changed'}
    options = [index[path] for path in anchor['option_paths'] if path in index]
    if len(options) != len(anchor['option_paths']):
        return {**result, 'reason': 'Original public option identity unavailable'}
    if not options:
        return {**result, 'reason': 'No public option matches the frozen goal aliases'}
    # For a named visibility feature, independently exposed public surface
    # visibility is stronger than assuming an untyped menu supports Checked.
    if anchor['surface_role'] and anchor['surface_was_exposed']:
        surfaces = [n for n in rows if n['role'] == anchor['surface_role'] and within(n, anchor['frame_path'])]
        result['complete'] = any(n.get('showing') for n in surfaces) == task['desired_checked']
        result['proof'] = 'Public surface visibility in original owning frame; complete independent traversal'
        return result
    truths = []
    for option in options:
        if option.get('checked') is True:
            truths.append(True)
        elif (option['role'] in CHECKABLE_ROLES or option['path'] in anchor['initial_checked_paths']) and type(option.get('checked')) is bool:
            truths.append(False)
    if truths and len(set(truths)) == 1:
        result['complete'] = truths[0] == task['desired_checked']
        result['proof'] = 'Public Checked truth on declared checkable or positively observed state support'
    else:
        result['reason'] = 'Public option exists but requested state truth is not established'
    return result
