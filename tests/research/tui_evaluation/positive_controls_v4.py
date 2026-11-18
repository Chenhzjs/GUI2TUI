"""Developer qualification selectors, never used as a model action prefix.

Choose only the exact currently advertised goal activation, not SetFocus on
the same control. This is a versioned local positive control, not a general
agent planner or an interpretation of provider-defined effects.
"""
from oracle_v3 import ACTION_ROLES, CHECKABLE_ROLES

ACTIVATION_NAMES = ('click', 'press', 'activate', 'toggle')


def candidates(task, response, selector=None):
    doc = response['observation']
    if task['oracle'] == 'document_exact' and selector is None:
        targets = {p['source'] for p in doc['text_payloads']
                   if p.get('read', {}).get('text') == task.get('initial_public_text', task['initial_text'])}
        return [o for o in doc['operations'] if o['target'] in targets
                and o['kind'] == 'replace_text' and o['agent_invocable']]
    selector = selector or {'labels': task['oracle_labels'], 'roles': ACTION_ROLES}
    labels = {s.strip() for s in selector['labels']}
    nodes = [n for n in doc['nodes'] if n.get('native_role') in selector['roles']
             and (n.get('label') or '').strip() in labels]
    typed = [n for n in nodes if n.get('native_role') in CHECKABLE_ROLES]
    if typed:
        nodes = typed
    targets = {n['id'] for n in nodes}
    return [o for o in doc['operations'] if o['target'] in targets and o['kind'] == 'action'
            and o['agent_invocable'] and (o.get('name') or '').casefold() in ACTIVATION_NAMES]


def choose(task, response, selector=None):
    ops = candidates(task, response, selector)
    if len(ops) == 1:
        return ops[0]
    nodes = {n['id']: n for n in response['observation']['nodes']}
    buttons = [o for o in ops if nodes[o['target']].get('native_role') in ('button', 'push button')]
    return buttons[0] if len(buttons) == 1 else None
