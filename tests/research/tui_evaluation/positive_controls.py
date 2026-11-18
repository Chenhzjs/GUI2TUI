"""Pre-model public-capability controls; never a prefix in model runs.

All writes use explicitly named published G2T operations and fresh observations.
Unknown operations are never retried. These are task data, not production rules.
"""
import json

from harness import R, app_session, oracle, save


def unique(items, description):
    if len(items) != 1:
        raise ValueError(f'{description}: expected one exact public operation, got {len(items)}')
    return items[0]


def run(task, bridge):
    response = bridge.request('observe_tui_text', width=100, height=30)
    receipts = []

    def send(operation, parameter=None):
        nonlocal response
        doc = response['observation']
        receipts.append(bridge.execute(doc, {**operation, 'operation_id': operation['id'],
                                             'parameter': parameter}))
        response = bridge.request('observe_tui_text', width=100, height=30)

    def named_action(targets):
        operations = response['observation']['operations']
        for name in ('click', 'Press', 'press', 'activate'):
            matches = [op for op in operations if op['target'] in targets
                       and op['kind'] == 'action' and op.get('name') == name
                       and op.get('agent_invocable') is True]
            if matches:
                return unique(matches, 'explicitly named action ' + name)
        raise ValueError('No explicitly compatible advertised named action')

    # Preserve the real first-launch warning; discharge it once through public OK.
    doc = response['observation']
    if any(s.get('active') and s.get('modal') for s in doc['scopes']):
        targets = {n['id'] for n in doc['nodes'] if n.get('label') == 'OK'}
        send(named_action(targets))
        if any(s.get('active') and s.get('modal') for s in response['observation']['scopes']):
            raise ValueError('Startup dialog remains; unknown action was not replayed')

    doc = response['observation']
    if task['oracle'] == 'document_exact':
        expected = task.get('initial_public_text', task['initial_text'])
        targets = {n['id'] for n in doc['nodes'] if n.get('value') == expected}
        targets.update(p['source'] for p in doc['text_payloads']
                       if p.get('read', {}).get('text') == expected)
        operation = unique([op for op in doc['operations'] if op['kind'] == 'replace_text'
                            and op['target'] in targets and op.get('agent_invocable') is True],
                           'document public EditableText')
        send(operation, task['literals'][0])
    elif task['oracle'] == 'toggle':
        targets = {n['id'] for n in doc['nodes'] if n.get('label') in task['oracle_labels']
                   and ('oracle_role' not in task or n.get('native_role') == task['oracle_role'])}
        send(named_action(targets))
    elif task['oracle'] == 'close_b':
        targets = {n['id'] for n in doc['nodes'] if n.get('label') == 'report-b.txt'
                   and n.get('role') == 'Tab'}
        selection = [op for op in doc['operations'] if op['target'] in targets
                     and op['kind'] == 'selection' and op.get('selected') is True
                     and op.get('agent_invocable') is True]
        if selection:
            send(unique(selection, 'public Report B tab selection'))
        else:
            send(named_action(targets))
        doc = response['observation']
        index = {n['id']: n for n in doc['nodes']}

        def in_file_menu(node):
            parent = node.get('parent')
            while parent is not None:
                if index[parent].get('label') == 'File':
                    return True
                parent = index[parent].get('parent')
            return False

        targets = {n['id'] for n in doc['nodes'] if n.get('label') in
                   ('Close', 'Close Tab', 'Close Document') and in_file_menu(n)}
        send(named_action(targets))
    return receipts


if __name__ == '__main__':
    rows = []
    tasks = json.loads((R / 'task-intents-v3.json').read_text())['tasks']
    for index, task in enumerate(tasks):
        case = R / 'positive-controls' / task['id']
        row = {'task': task['id'], 'provider_calls': 0}
        try:
            with app_session(task, case, 1050 + index) as bridge:
                row['before'] = oracle(case, 'before')
                if row['before']['complete'] is not False:
                    raise ValueError('Unsatisfied initial task not established')
                row['receipts'] = run(task, bridge)
                row['after'] = oracle(case, 'after')
                row['passed'] = row['after']['complete'] is True
        except Exception as error:
            row.update(passed=False, error=str(error))
        save(case / 'control-result.json', row)
        rows.append(row)
        print(json.dumps(row, ensure_ascii=False), flush=True)
    save(R / 'positive-control-summary.json', {'rows': rows, 'provider_calls': 0,
                                               'not_model_successes': True})
