"""Independent reset qualification for disposable research sessions.

This compares public state after rebuilding the entire isolated HOME/display/
input fixture. It is not a GUI undo implementation or an in-place app-file edit.
No signature, oracle result or original text is sent to the task model.
"""
from collections import Counter
import hashlib
import json


def signature(ax, *, public_input):
    if not ax.get('application_registered') or ax.get('errors'):
        raise ValueError('Restoration unknown: incomplete independent AX acquisition')
    def normalize(value):
        if isinstance(value, str): return value.replace(public_input, '<isolated-input>')
        if isinstance(value, list): return [normalize(x) for x in value]
        if isinstance(value, dict): return {k: normalize(v) for k,v in value.items()}
        return value
    rows = []
    for row in ax['rows']:
        if row.get('redacted') or 'password' in row.get('role','').lower():
            raise ValueError('Protected content cannot be qualified/exported by this diagnostic')
        # Object paths and PID are runtime identity, not transferable state.
        state = normalize({k:v for k,v in row.items() if k != 'path'})
        if 'parents' in state: state['parents']=[{k:v for k,v in p.items() if k != 'path'} for p in state['parents']]
        if 'states' in state: state['states'] = sorted(state['states'])
        rows.append(json.dumps(state, sort_keys=True, ensure_ascii=False, separators=(',',':')))
    return Counter(rows)


def qualify(before, after, *, before_input, after_input):
    expected = signature(before, public_input=before_input)
    actual = signature(after, public_input=after_input)
    encode=lambda x:json.dumps(sorted(x.items()),ensure_ascii=False).encode()
    return {'version':'gui2tui.isolated-reset-qualification.v1',
            'public_state_equal':expected==actual,
            'before_sha256':hashlib.sha256(encode(expected)).hexdigest(),
            'after_sha256':hashlib.sha256(encode(actual)).hexdigest(),
            'missing_rows':list((expected-actual).elements()),
            'extra_rows':list((actual-expected).elements()),
            'identity_policy':'PID/AX object paths replaced by fresh runtime authority; input root normalized only',
            'coverage':'all fields and parent topology in independent AX capture; not private/global system state',
            'mechanism':'new isolated environment from frozen setup, not GUI inverse actions',
            'evaluator_only':True}
