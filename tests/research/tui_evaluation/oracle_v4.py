"""Versioned qualification evidence rules; no actions or model/G2T imports.

Rules are separate, frozen research data. Reading a settings dialog may require
an explicitly logged controller action; this module never opens one. Original
window/content anchors and failed/partial-read boundaries still apply. v3 and
its archived results remain unchanged.
"""
import copy
import re

from oracle_v3 import evaluate as evaluate_v3, within, CHECKABLE_ROLES

VERSION = 'gui2tui.independent-AX-oracle.v4'


def evaluate(task, snapshot, anchor=None, rule=None, external=None):
    result = evaluate_v3(task, snapshot, copy.deepcopy(anchor))
    result['version'] = VERSION
    if rule is None or task['oracle'] == 'document_exact':
        return result
    result.update(complete=None, reason=None)
    rows = snapshot.get('rows', [])
    if (not snapshot.get('application_registered') or snapshot.get('errors')
            or any(n.get('descendant_coverage') or n.get('selection_unavailable') for n in rows)):
        return {**result, 'reason': 'Unavailable/failed/partial independent AX acquisition'}
    index = {n['path']: n for n in rows}
    if len(index) != len(rows):
        return {**result, 'reason': 'Ambiguous independent AX identity'}
    current = result['anchor']
    if current is None:
        return {**result, 'reason': 'Original document/window anchor not established'}
    if anchor is None:
        current['evidence_rule'] = copy.deepcopy(rule)
        current['process_id'] = snapshot.get('pid')
    if (type(snapshot.get('pid')) is not int or snapshot['pid'] <= 0
            or current.get('evidence_rule') != rule or snapshot['pid'] != current.get('process_id')):
        return {**result, 'reason': 'Frozen evidence rule or process identity changed'}
    frame = index.get(current['frame_path'])
    if not frame or not frame.get('showing'):
        return {**result, 'reason': 'Original owning window unavailable'}
    body = index.get(current.get('text_path'))
    if task['editor']:
        if not body or 'text' not in body:
            return {**result, 'reason': 'Original exact public document unavailable'}
        unchanged = body['text'] == current['initial_public_text']
    else:
        unchanged = frame.get('label') == current['initial_frame_label']
    result['preserved_public_content'] = unchanged
    if not unchanged:
        return {**result, 'complete': False, 'reason': 'Required original public content changed'}
    kind = rule['kind']
    proof = {'rule': copy.deepcopy(rule), 'source_paths': []}
    truth = None
    if kind == 'text_default_attribute':
        attrs = body.get('text_default_attributes') if body else None
        if not isinstance(attrs, dict) or body.get('text_attribute_error'):
            return {**result, 'reason': 'Original body public Text defaults unavailable'}
        value = attrs.get(rule['key'])
        proof.update(source_paths=[body['path']], attribute_value=value)
        if value in rule['true_values']:
            truth = True
        elif value in rule['false_values']:
            truth = False
    elif kind == 'checked_dialog':
        dialogs = [n for n in rows if n['role'] == 'dialog' and n.get('showing')
                   and (n.get('label') or '').strip() == rule['dialog_label']]
        if len(dialogs) != 1:
            return {**result, 'reason': 'Unique public evidence dialog not currently exposed'}
        options = [n for n in rows if n['role'] in CHECKABLE_ROLES and n.get('showing')
                   and (n.get('label') or '').strip() in rule['labels']
                   and within(n, dialogs[0]['path'])]
        if len(options) != 1 or type(options[0].get('checked')) is not bool:
            return {**result, 'reason': 'Unique declared public checkable source unavailable'}
        truth = options[0]['checked']
        proof['source_paths'] = [dialogs[0]['path'], options[0]['path']]
    elif kind == 'surface_visibility':
        surfaces = [n for n in rows if n['role'] == rule['role'] and within(n, current['frame_path'])]
        if not surfaces and not current.get('surface_was_exposed'):
            return {**result, 'reason': 'No public surface evidence established'}
        truth = any(n.get('showing') for n in surfaces)
        proof['source_paths'] = [n['path'] for n in surfaces]
    elif kind == 'external_window_fullscreen':
        # Explicit independent evaluator endpoint, never model/production input.
        external = external or {}
        windows = external.get('windows', [])
        if (external.get('source') != 'read-only public X11 EWMH'
                or external.get('exact_process_id') != snapshot['pid']
                or external.get('clients', {}).get('exit') != 0
                or not external.get('unique_owning_window') or len(windows) != 1):
            return {**result, 'reason': 'Independent exact-process owning window unavailable/ambiguous'}
        window = windows[0]
        pid = window.get('pid_property', {})
        state = window.get('state_property', {})
        match = re.fullmatch(r'_NET_WM_STATE\(ATOM\) =\s*(.*?)\s*', state.get('stdout', ''))
        pid_match = re.fullmatch(r'_NET_WM_PID\(CARDINAL\) =\s*(\d+)\s*', pid.get('stdout', ''))
        if (pid.get('exit') != 0 or state.get('exit') != 0 or not match or not pid_match
                or int(pid_match[1]) != snapshot['pid'] or not window.get('window')):
            return {**result, 'reason': 'Independent window properties failed/missing/foreign'}
        if anchor is None:
            current['external_window'] = window['window']
        if current.get('external_window') != window['window']:
            return {**result, 'reason': 'Original independent window identity unavailable'}
        truth = '_NET_WM_STATE_FULLSCREEN' in [x.strip() for x in match[1].split(',')]
        proof.update(source='read-only public X11 EWMH', window=window['window'],
                     source_paths=[current['frame_path']], raw_state=state['stdout'])
    else:
        return {**result, 'reason': 'Unsupported frozen evidence rule'}
    result['proof'] = proof
    if truth is None:
        return {**result, 'reason': 'Public evidence does not establish requested state truth'}
    result.update(complete=truth == task['desired_checked'], observed_state=truth)
    return result
