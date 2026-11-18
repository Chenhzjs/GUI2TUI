"""Current-client paired RQ2 runner. No paid dispatch without explicit approval.

The historic run.py and its old allowance are not imported. A local preflight
uses the real planner/loop with a non-network stub, never a model experiment.
"""
import argparse
import copy
import datetime
import hashlib
import itertools
import json
import os
from pathlib import Path
import random
import signal
import subprocess
import sys
import time
from unittest.mock import patch

CONTEXT_RESERVE = 1048576  # Conservative documented 1M context upper bound.
PEAK_INPUT_USD = .3 / 1000000
PEAK_OUTPUT_USD = 1.2 / 1000000


def digest_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open('x') as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)


def save_raw(path, raw):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open('xb') as stream:
        stream.write(raw)


def schedule(tasks, arms):
    order = list(tasks)
    random.Random(20261031).shuffle(order)
    permutations = list(itertools.permutations(arms))
    return [{'task': task['id'], 'arm': arm, 'repeat': 1}
            for i, task in enumerate(order) for arm in permutations[i % len(permutations)]]


def require_approval(approval, protocol, protocol_sha, freeze_sha):
    if (not approval or approval.get('approved') is not True
            or approval.get('protocol_sha256') != protocol_sha
            or approval.get('freeze_sha256') != freeze_sha
            or approval.get('model') != protocol['proposal_model']
            or approval.get('new_budget') != protocol['proposal_budget']
            or not approval.get('user_authorization_record')):
        raise ValueError('Missing/mismatched explicit new model/budget approval; no HTTP authorized')


class Ledger:
    """Reserve the whole provider context before dispatch; unknown usage stops."""
    def __init__(self, limits):
        self.limits = limits
        self.input = self.output = 0
        self.usd = 0.0
        self.stop = None
        self.response_model = None
        self.calls = []

    def reserve(self, output):
        from jev_anything.tui import BudgetExceeded
        cost = CONTEXT_RESERVE * PEAK_INPUT_USD + output * PEAK_OUTPUT_USD
        if (self.stop or self.input + CONTEXT_RESERVE > self.limits['new_input_tokens']
                or self.output + output > self.limits['new_output_tokens']
                or self.usd + cost > self.limits['USD_upper_bound'] + 1e-12):
            raise BudgetExceeded('New batch budget/stop gate; complete request retained, not sent')
        return {'input': CONTEXT_RESERVE, 'output': output, 'USD': cost}

    def finish(self, reservation, usage, model, meta):
        usage = usage if isinstance(usage, dict) else {}
        prompt, output = usage.get('prompt_tokens'), usage.get('completion_tokens')
        known = type(prompt) is int and 0 <= prompt <= reservation['input']
        known = known and type(output) is int and 0 <= output <= reservation['output']
        if not known:
            prompt, output = reservation['input'], reservation['output']
            self.stop = 'provider_usage_unknown_or_outside_reservation'
        if not isinstance(model, str) or not model:
            self.stop = self.stop or 'provider_model_identity_unknown'
        elif self.response_model is None:
            self.response_model = model
        elif model != self.response_model:
            self.stop = self.stop or 'provider_response_model_changed'
        # Peak cache-miss pricing is a conservative envelope, not a measured bill.
        self.input += prompt
        self.output += output
        self.usd += prompt * PEAK_INPUT_USD + output * PEAK_OUTPUT_USD
        self.calls.append({**meta, 'usage': usage, 'usage_known': known,
                           'charged_input': prompt, 'charged_output': output,
                           'response_model': model, 'reserved': reservation})

    def value(self):
        return {'new_batch_only': True, 'charged_input_tokens': self.input,
                'charged_output_tokens': self.output, 'conservative_USD_envelope': self.usd,
                'not_an_actual_bill': True, 'stop': self.stop,
                'response_model': self.response_model, 'calls': self.calls}


def main(*, provider_retries=0, inspect_settings=True, capture_callback=None, study_suffix='v5',
         record_events=False, preflight_tasks=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--preflight', action='store_true')
    parser.add_argument('--run', action='store_true')
    parser.add_argument('--approval', type=Path)
    args = parser.parse_args()
    if args.preflight == args.run:
        parser.error('Choose --preflight or --run')
    root = args.evidence.resolve()
    sys.path[:0] = [str(root / 'client-src'), str(root / 'src'), str(root)]
    protocol_file, freeze_file = root / 'protocol-proposal.json', root / 'freeze.json'
    protocol = json.loads(protocol_file.read_text())
    frozen = json.loads(freeze_file.read_text())
    for name, expected in frozen['sha256'].items():
        if digest_file(name) != expected:
            raise ValueError('Frozen source/input changed: ' + name)
    def unchanged():
        if any(digest_file(name) != expected for name, expected in frozen['sha256'].items()):
            raise ValueError('Frozen inputs changed during batch; no further dispatch')
    # Check authorization before touching a credential, session or application.
    if args.run:
        approval = json.loads(args.approval.read_text()) if args.approval else None
        require_approval(approval, protocol, digest_file(protocol_file), digest_file(freeze_file))
    import requests
    import jev_anything.tui as tui
    from jev_anything.deepseek import DeepSeekConfig, DeepSeekClient
    from controls_v2 import COMMON_INSTRUCTION, audit, project
    from oracle_v4 import evaluate
    from harness import app_session, C
    from gui_session_lock import exclusive_gui_environment

    tasks = json.loads((root / 'tasks-freeze.json').read_text())['tasks']
    slots = schedule(tasks, protocol['arms'])
    mode = 'model' if args.run else 'preflight'
    destination = root / mode
    destination.mkdir()  # No implicit resume, overwrite or renewed allowance.
    ledger = Ledger(protocol['proposal_budget'])
    key = os.environ.get('DEEPSEEK_API_KEY', '').strip() if args.run else 'offline-placeholder'
    if not key:
        raise ValueError('DEEPSEEK_API_KEY is not configured; no HTTP sent')
    config = DeepSeekConfig(api_key=key, model=protocol['proposal_model'],
                            api_url=protocol['proposal_api_url'], max_tokens=768, timeout=60)
    common_system = tui.SYSTEM.replace(
        'Use the actual partial Human TUI, public state, exact current operation IDs,',
        'Use the supplied public interface, public state, exact current operation IDs,')
    common_system += '\n' + COMMON_INSTRUCTION
    remote = frozen['remote_root']

    def acquire(case, stem, external=False):
        folder = remote + '/' + str(case.relative_to(root))
        reader, variable, suffix = ('x11_state.py', 'X11_OUTPUT', '-X11.json') if external else ('attribute_ax.py', 'AX_OUTPUT', '-AX.json')
        result = subprocess.run(['docker', 'exec', '--user', '501', C, 'sh', '-c',
            '. "$1/session.env"; export CASE_ROOT="$1"; export "$2=$3"; exec /usr/bin/python3 "$4"',
            'independent-evaluation', folder, variable, stem + suffix, remote + '/harness/' + reader],
            capture_output=True, text=True, timeout=60)
        if result.returncode:
            save(case / (stem + '-acquisition-error' + suffix), {'exit': result.returncode, 'stderr': result.stderr})
            return {} if external else {'application_registered': False, 'errors': ['acquisition failed'], 'rows': []}
        return json.loads((case / (stem + suffix)).read_text())

    def verdict(task, case, stem, anchor, rule):
        ax = acquire(case, stem)
        x11 = acquire(case, stem, True) if rule and rule['kind'] == 'external_window_fullscreen' else None
        result = evaluate(task, ax, anchor, rule, x11)
        save(case / (stem + '-oracle.json'), result)
        return result

    def evaluate_after(task, bridge, case, anchor, rule):
        result = verdict(task, case, 'after', anchor, rule)
        if capture_callback is not None:
            capture_callback(task, case, 'after', json.loads((case / 'after-AX.json').read_text()))
        intervention = []
        if (inspect_settings and result['complete'] is None and result.get('preserved_public_content') is True
                and anchor and rule and rule['kind'] == 'checked_dialog'):
            # After the last model call only. No goal toggle, save, key or dialog dismissal.
            r = bridge.request('observe_tui_text', width=100, height=30)
            active = [s for s in r['observation']['scopes'] if s['active']]
            if len(active) == 1 and active[0]['kind'] in ('Window', 'Content'):
                def options(response):
                    d = response['observation']
                    targets = {n['id'] for n in d['nodes'] if (n.get('label') or '').strip() == 'Preferences'
                               and n.get('native_role') == 'menu item'}
                    return [o for o in d['operations'] if o['target'] in targets and o['kind'] == 'action'
                            and o['agent_invocable'] and (o.get('name') or '').lower() in ('click', 'press', 'activate')]
                ops = options(r)
                if len(ops) == 1:
                    r = bridge.request('tui_navigate', observation_id=r['observation']['observation_id'],
                                       action='find_action', query=ops[0]['label'], exact=False, width=100, height=30)
                    visible = [o for b in r['tui_view']['visible_bindings'] for o in b['operations']]
                    ops = [o for o in options(r) if o in visible]
                    if len(ops) == 1:
                        receipt = bridge.execute(r['observation'], {'operation_id': ops[0]['id'], 'parameter': None})
                        intervention.append({'purpose': 'evaluator_inspection_only', 'operation': ops[0], 'receipt': receipt})
                        save(case / 'evaluator-intervention.json', intervention)
                        result = verdict(task, case, 'inspected-after', anchor, rule)
        return result, intervention

    rows = []
    smoke = set(preflight_tasks) if preflight_tasks is not None else {'t002', 't008', 't011', 't015', 't019', 't024'}
    for slot_index, slot in enumerate(slots):
        unchanged()
        if args.preflight and slot['task'] not in smoke:
            continue
        task = next(t for t in tasks if t['id'] == slot['task'])
        case = destination / 'runs' / ('c%03d' % slot_index)
        row = {**slot, 'model_trial': False, 'provider_HTTP_calls': 0,
               'independent_task_completion': None, 'GUI_model_actions': 0,
               'evaluator_GUI_actions': 0, 'stub_calls': 0}
        if hasattr(ledger, 'begin_trial'):
            ledger.begin_trial((slot['task'], slot['arm']))
        if slot['task'] in protocol['not_run']:
            row.update(status='not_run_qualification', reason=protocol['not_run'][slot['task']])
            save(case / 'summary.json', row)
            rows.append(row)
            continue
        if ledger.stop:
            row.update(status='not_attempted_batch_stop', reason=ledger.stop)
            save(case / 'summary.json', row)
            rows.append(row)
            continue
        started = time.monotonic()
        rule = protocol['oracle_rules'].get(task['id'])
        latest, proofs, events = {}, [], []
        http_session = None
        try:
            display = frozen['display_base_model' if args.run else 'display_base_preflight'] + slot_index
            existing = subprocess.run(['docker', 'exec', C, 'test', '-e', '/tmp/g2t-study-home/c' + str(display)],
                                      capture_output=True)
            if existing.returncode != 1:
                raise RuntimeError('Fresh isolated HOME unavailable; refuse reuse or deletion')
            with exclusive_gui_environment(C), app_session(task, case, display) as bridge:
                original = bridge.request
                def observed(command, **kw):
                    value = original(command, **kw)
                    if value.get('observation') is not None:
                        latest['response'] = value
                    return value
                bridge.request = observed
                before = verdict(task, case, 'before', None, rule)
                row['oracle_before'] = before
                if capture_callback is not None:
                    capture_callback(task, case, 'before', json.loads((case / 'before-AX.json').read_text()))
                if before['anchor'] is None:
                    row['status'] = 'not_attempted_initial_anchor_unknown'
                else:
                    def emit(event):
                        events.append(event)
                        if record_events:
                            with (case / 'events.jsonl').open('a') as stream:
                                stream.write(json.dumps(event, ensure_ascii=False, separators=(',', ':'), allow_nan=False) + '\n')
                        if event['kind'] == 'decision_request':
                            save(case / 'requests' / ('%03d.json' % sum(e['kind'] == 'decision_request' for e in events)), event)
                            if args.run:
                                try:
                                    ledger.reserve(config.max_tokens)
                                except tui.BudgetExceeded:
                                    mark_reservation_stop(ledger)
                                    raise
                    class Planner(tui.TuiPlanner):
                        def plan(self, state):
                            transformed = project(state, latest['response'], slot['arm'])
                            proofs.append(audit(state, latest['response'], transformed, slot['arm']))
                            return super().plan(transformed)
                    class Stub:
                        metadata = {}
                        def __init__(self):
                            self.config = config
                            self.assistant_content = None
                        def complete_json(self, raw):
                            assert tui.decode_request_state(raw) is not None
                            row['stub_calls'] += 1
                            self.assistant_content = json.dumps({'kind': 'observe' if row['stub_calls'] == 1 else 'abstain',
                                                                 'reason': 'offline transport preflight only'})
                            save_raw(case / 'stub' / ('%03d-request.json' % row['stub_calls']), raw)
                            save(case / 'stub' / ('%03d-reply.json' % row['stub_calls']), {'raw_assistant': self.assistant_content,
                                                                                     'not_a_model_reply': True})
                            return json.loads(self.assistant_content)
                    if args.run:
                        http_session = requests.Session()
                        real_send = http_session.send
                        def capture(prepared, **kw):
                            unchanged()
                            raw = prepared.body
                            expected = next(e for e in reversed(events) if e['kind'] == 'decision_request')
                            expected_raw = json.dumps(expected['request'], ensure_ascii=False, separators=(',', ':'), allow_nan=False).encode()
                            if raw != expected_raw or prepared.url != config.api_url or key.encode() in raw:
                                raise ValueError('Actual request/source/credential boundary mismatch')
                            if tui.decode_request_state(raw) != expected['state']:
                                raise ValueError('Actual request failed full state reconstruction')
                            if any(marker in raw for marker in (b'oracle_labels', b'desired_checked', b'goal_selector', b'initial_public_text_source')):
                                raise ValueError('Oracle/reference metadata entered model request')
                            reservation = ledger.reserve(config.max_tokens)
                            number = row['provider_HTTP_calls']
                            save_raw(case / 'http' / ('%03d-request.json' % number), raw)
                            row['provider_HTTP_calls'] += 1
                            response, usage, model, request_error = None, {}, None, None
                            sent_at = datetime.datetime.now(datetime.timezone.utc).isoformat()
                            http_tick = time.monotonic()
                            try:
                                response = real_send(prepared, **kw)
                                body = response.content.replace(key.encode(), b'<redacted-key>')
                                save_raw(case / 'http' / ('%03d-response.json' % number), body)
                                data = response.json()
                                usage, model = data.get('usage') or {}, data.get('model')
                                return response
                            except Exception as error:
                                request_error = {'type':type(error).__name__, 'message':str(error).replace(key, '<redacted-key>')}
                                raise
                            finally:
                                ledger.finish(reservation, usage, model, {**slot, 'slot_index': slot_index,
                                              'call': number, 'sent_at_UTC': sent_at,
                                              'provider_wall_seconds': time.monotonic() - http_tick,
                                              'HTTP_status': response.status_code if response is not None else None,
                                              **({'request_error':request_error} if record_events and request_error else {})})
                                save(destination / 'ledger' / ('%04d.json' % len(ledger.calls)), ledger.value())
                                if ledger.stop:
                                    raise tui.JevError('Provider accounting/identity stop; no plan may execute: ' + ledger.stop)
                        http_session.send = capture
                        client = DeepSeekClient(config, session=http_session)
                    else:
                        client = Stub()
                    with tui.command_counter(frozen['counter_python'], frozen['tokenizer']) as counter:
                        planner = Planner(client, counter, tui.Budget(protocol['max_calls'], protocol['max_prompt_tokens'],
                                                                     protocol['max_run_input_tokens']), emit=emit,
                                          provider_retries=provider_retries)  # v5 defaults to historical no-retry.
                        def deadline(*_):
                            raise RuntimeError('Frozen model-run wall deadline')
                        prior_handler = signal.signal(signal.SIGALRM, deadline)
                        signal.alarm(max(1, int(240 - (time.monotonic() - started))))
                        try:
                            with patch.object(tui, 'SYSTEM', common_system), patch.object(tui, 'PROMPT_VERSION', tui.PROMPT_VERSION + '-study-interfaces-' + study_suffix):
                                outcome = tui.run_tui(task['goal'], bridge, planner, literals=task['literals'],
                                                      max_steps=8, max_actions=8, width=100, height=30, emit=emit)
                        finally:
                            signal.alarm(0)
                            signal.signal(signal.SIGALRM, prior_handler)
                    row.update(status=outcome['status'], model_done=outcome['status'] == 'model_completed',
                               GUI_model_actions=outcome['gui_operation_attempts'])
                    save(case / 'outcome.json', outcome)
                    tick = time.monotonic()
                    prior_handler = signal.signal(signal.SIGALRM, deadline)
                    signal.alarm(60)
                    try:
                        final, intervention = evaluate_after(task, bridge, case, before['anchor'], rule)
                    finally:
                        signal.alarm(0)
                        signal.signal(signal.SIGALRM, prior_handler)
                    row.update(oracle_after=final, independent_task_completion=final['complete'],
                               evaluator_GUI_actions=len(intervention), evaluator_wall_seconds=time.monotonic() - tick)
                    save(case / 'interface-proofs.json', proofs)
        except Exception as error:
            row.update(status='harness_or_environment_error', error=str(error).replace(key, '<redacted-key>'))
            if args.run:
                ledger.stop = ledger.stop or 'harness_or_environment_error_stop_for_review'
        finally:
            if http_session:
                http_session.close()
        row['wall_seconds'] = time.monotonic() - started
        row['model_trial'] = args.run and row['provider_HTTP_calls'] > 0
        save(case / 'summary.json', row)
        rows.append(row)
        print(json.dumps({k: row.get(k) for k in ('task', 'arm', 'status', 'provider_HTTP_calls', 'stub_calls', 'evaluator_GUI_actions')}, ensure_ascii=False), flush=True)
    save(destination / 'summary.json', {'mode': mode, 'rows': rows, 'schedule_all_24_tasks': slots,
                                      'ledger': ledger.value(), 'model_trials': sum(r['model_trial'] for r in rows),
                                      'RQ1_equal_information': False, 'not_model_results': bool(args.preflight)})


def mark_reservation_stop(ledger):
    """Per-trial reservation exhaustion does not cancel the remaining batch."""
    if getattr(ledger, 'last_reservation_scope', None) != 'trial':
        ledger.stop = ledger.stop or 'new_batch_budget_limit'


if __name__ == '__main__':
    main()
