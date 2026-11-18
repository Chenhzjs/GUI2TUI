"""Independent GUI visual-review records, never an Agent semantic source.

A pending screenshot is not success. Review decisions require actual image
hashes, an identified reviewer and explicit condition checks. Exact editor text
still needs independent byte-exact AX evidence. No model self-report is read.
"""
import copy
import hashlib
import json
from pathlib import Path

VERSION = 'gui2tui.independent-visual-review.v1'
SETTING_CHECK = 'goal_setting_visibly_satisfied'
PRESERVE_CHECK = 'original_document_or_image_and_window_open'


def image_identity(path):
    path = Path(path).resolve()
    raw = path.read_bytes()
    if not raw.startswith(b'\x89PNG\r\n\x1a\n'):
        raise ValueError('Visual review needs the actual captured PNG')
    return {'path': str(path), 'sha256': hashlib.sha256(raw).hexdigest()}


def make_case(task, ax_verdict, before_image, after_image, *, owner_verified,
              isolated_public_fixture, contains_protected_content=False):
    if (owner_verified is not True or isolated_public_fixture is not True
            or contains_protected_content):
        raise ValueError('GUI capture/review requires an exact owned, public isolated fixture')
    if task['feature'] == 'replace':
        raise ValueError('Screenshots cannot establish byte-exact text replacement')
    return {'version': VERSION, 'task': task['id'], 'goal': task['goal'],
            'editor_exact_text_required': task['editor'],
            'independent_AX': copy.deepcopy(ax_verdict),
            'before': image_identity(before_image), 'after': image_identity(after_image),
            'required_checks': [SETTING_CHECK, PRESERVE_CHECK],
            'review': None, 'independent_task_completion': None,
            'owner_verified': True, 'isolated_public_fixture': True,
            'Agent_images_or_gold_supplied': False}


def reviewed(case, *, reviewer, checks, note, timing='prespecified'):
    if not isinstance(reviewer, str) or not reviewer.strip():
        raise ValueError('Name the actual visual reviewer')
    if set(checks) != set(case['required_checks']) or any(v is not None and type(v) is not bool
                                                        for v in checks.values()):
        raise ValueError('Every frozen visual condition needs true/false/unknown')
    if not isinstance(note, str) or not note.strip():
        raise ValueError('Record what was actually visible, without model self-evaluation')
    for key in ('before', 'after'):
        if image_identity(case[key]['path']) != case[key]:
            raise ValueError('Captured image changed or belongs to another review')
    result = copy.deepcopy(case)
    ax = case['independent_AX']
    visual = False if False in checks.values() else True if all(v is True for v in checks.values()) else None
    # Preserve known independent AX failures. A screenshot cannot rescue changed
    # required content, nor can an unseen state be assumed to have disappeared.
    if ax.get('preserved_public_content') is False:
        complete, reason = False, 'Required original content changed'
    elif ax.get('complete') is True and visual is False:
        complete, reason = None, 'AX/visual disagreement requires review'
    elif ax.get('complete') is False:
        complete = False if visual is not True else None
        reason = 'AX/visual disagreement requires review' if visual is True else 'Independent AX or visual condition failed'
    elif case['editor_exact_text_required'] and ax.get('preserved_public_content') is not True:
        complete, reason = None, 'Exact original editor text is not independently established'
    elif visual is None:
        complete, reason = None, 'Visual conditions remain unknown'
    else:
        complete, reason = visual, 'Explicit GUI visual conditions and content constraints reviewed'
    result.update(review={'reviewer': reviewer, 'checks': checks, 'note': note,
                          'assessment_timing': timing}, independent_task_completion=complete,
                  visual_setting_satisfied=checks[SETTING_CHECK], reason=reason)
    return result


def save_new(path, value):
    with Path(path).open('x') as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)
        stream.write('\n')
