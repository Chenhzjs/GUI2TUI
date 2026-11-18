"""Frozen current-runner observation study, with a shared paid-token ledger.

Run --freeze first, then --run. All raw requests and failed runs are retained.
This is a research driver, not a second production GUI organizer or executor.
"""
import argparse
import copy
import datetime
import hashlib
import json
import os
from pathlib import Path
import signal
import sys
import time
from dataclasses import replace

import requests


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def check_input_allowance(used, estimated, cap):
    if used + estimated + 512 > cap:
        from jev_anything.tui import BudgetExceeded
        raise BudgetExceeded('Global study input cap: complete request retained, not sent')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--freeze', action='store_true')
    parser.add_argument('--run', action='store_true')
    args = parser.parse_args()
    if args.freeze == args.run:
        parser.error('Choose exactly one of --freeze and --run')
    os.umask(0o077)
    root = args.evidence.resolve()
    sys.path[:0] = [str(root), str(root / 'client-src')]
    from harness import app_session, save, settled_oracle
    from representation import project, execution_inventory
    from jev_anything.deepseek import DeepSeekClient, DeepSeekConfig
    import jev_anything.tui as tui

    # Common instruction change applies to every arm. The loaded client source
    # remains immutable. No treatment-specific task hint is added.
    common_system = tui.SYSTEM.replace(
        'Use the actual partial Human TUI, public state, exact current operation IDs,',
        'Use the supplied public interface observation, exact current operation IDs,')
    common_system += '''
An observation can contain Human TUI text, structured_presentation, or a
full_public_document. These are different presentations of public evidence.
Only tui_view.visible_bindings supplies executable IDs in every condition.
Additional offscreen facts never authorize an operation; navigate to expose it.
Navigation is the same Rust interface in every condition. If the view has no
text field, inspect structured facts and use node_state/node_value evidence;
view_text evidence always means the actual currently rendered Human view.'''
    tui.SYSTEM = common_system
    tui.PROMPT_VERSION = f'{tui.PROMPT_VERSION}-study-neutral1'
    tasks = json.loads((root / 'task-intents-v3.json').read_text())['tasks']
    anchors = [next(t for t in tasks if t['application'] == app)['id']
               for app in ('l3afpad', 'featherpad', 'pluma', 'ristretto', 'eom')]
    schedule = []
    # Balanced primary pairs, then balanced auxiliary and transport controls.
    # The full-document condition is an explicitly single-repeat cost diagnostic.
    for repetition in range(2):
        for index, task in enumerate(tasks):
            arms = ['shared_tui', 'structured']
            if (index + repetition) % 2:
                arms.reverse()
            for arm in arms:
                schedule.append({'task': task['id'], 'arm': arm, 'repeat': repetition + 1,
                                 'family': 'primary'})
    for repetition in range(2):
        for index, ident in enumerate(anchors):
            arms = ['no_aux', 'snapshot']
            if (index + repetition) % 2:
                arms.reverse()
            for arm in arms:
                schedule.append({'task': ident, 'arm': arm, 'repeat': repetition + 1,
                                 'family': 'ablation'})
    for ident in anchors:
        schedule.append({'task': ident, 'arm': 'full_evidence', 'repeat': 1,
                         'family': 'full-cost-diagnostic'})
    config = replace(DeepSeekConfig.from_env(), model='deepseek-flash',
                     max_tokens=768, timeout=60)
    if config.api_url != 'https://api.deepseek.com/chat/completions':
        raise ValueError('Frozen study requires the specified existing provider endpoint')
    counter_python = root.parent / 'input-budget-audit-20261027-173702/tokenizer-env/bin/python'
    tokenizer = root.parent / 'input-budget-audit-20261027-173702/official-tokenizer/tokenizer.json'
    counter = tui.command_counter(str(counter_python), str(tokenizer))
    params = {'max_calls': 6, 'max_actions': 6, 'max_prompt_tokens': 100000,
              'max_input_tokens_per_run': 100000, 'global_input_token_cap': 1000000,
              'output_tokens': 768, 'HTTP_retries': 0, 'TUI': [100, 30],
              'wall_limit_seconds': 240, 'human_handler': False,
              'automatic_resume_or_replay': False, 'input_encoding': 'plain',
              'token_cap_includes_cached_and_failed': True}
    files = [Path(__file__).resolve(), root / 'representation.py', root / 'harness.py',
             root / 'oracle.py', root / 'public_ax_v4.py', root / 'launch_v2.py',
             root / 'session_v2.sh', root / 'task-intents-v3.json', root / 'bin/gui2tui-agent',
             tokenizer, *sorted((root / 'client-src/jev_anything').glob('*.py'))]
    manifest = {str(path): sha(path) for path in files}
    freeze_path = root / 'model-freeze.json'
    if args.freeze:
        save(freeze_path, {'created_at': datetime.datetime.now().astimezone().isoformat(),
                          'parameters': params, 'schedule': schedule,
                          'common_system': common_system, 'source_sha256': manifest,
                          'prompt_version': tui.PROMPT_VERSION,
                          'primary_contrast': 'shared_tui minus structured',
                          'task_completion': 'independent public-AX oracle after the runner stops',
                          'failure_costs_included': True,
                          'different_observation_information_is_treatment': True,
                          'same_execution_inventory_and_Rust_navigation': True,
                          'structured_has_all_Rust_content_payloads': True,
                          'full_diagnostic_not_a_stability_estimate': True,
                          'no_oracle_or_controller_prefix_in_model': True})
        print(json.dumps({'frozen_runs': len(schedule), 'tasks': len(tasks),
                          'global_input_cap': 1000000}), flush=True)
        return
    frozen = json.loads(freeze_path.read_text())
    if (frozen['source_sha256'] != manifest or frozen['schedule'] != schedule
            or frozen['parameters'] != params or frozen['common_system'] != common_system):
        raise ValueError('Frozen source, task, schedule, prompt or budget changed')
    save(root / 'model-start.json', {'started_at': datetime.datetime.now().astimezone().isoformat(),
                                    'freeze_sha256': sha(freeze_path)})
    ledger = {'global_input_cap': 1000000, 'charged_input_tokens': 0,
              'actual_reported_input_tokens': 0, 'output_tokens': 0,
              'cache_hit_tokens': 0, 'cache_miss_tokens': 0,
              'provider_attempts': 0, 'calls': [], 'runs': []}

    def save_ledger():
        # Atomic private replacement applies only to this run's current ledger.
        temporary = root / 'usage-ledger.tmp'
        temporary.write_text(json.dumps(ledger, ensure_ascii=False, indent=2))
        temporary.replace(root / 'usage-ledger.json')

    def deadline(*_):
        raise RuntimeError('Frozen per-run wall limit reached')

    signal.signal(signal.SIGALRM, deadline)
    for slot_index, slot in enumerate(schedule):
        if ledger['charged_input_tokens'] >= 1000000 - 1024:
            ledger['runs'].extend({**s, 'status': 'not_attempted_global_budget',
                                   'provider_calls': 0} for s in schedule[slot_index:])
            break
        if any(sha(path) != checksum for path, checksum in manifest.items()):
            raise ValueError('Frozen study source changed; no further model requests')
        task = next(t for t in tasks if t['id'] == slot['task'])
        case = root / 'runs' / f"{slot_index:02d}-{slot['task']}-{slot['arm']}-r{slot['repeat']}"
        summary = {**slot, 'provider_calls': 0, 'input_tokens': 0, 'output_tokens': 0,
                   'independent_task_completion': None, 'model_done': False}
        started = time.monotonic()
        planner = trace = session = None
        call_start = ledger['provider_attempts']
        spent_start = ledger['charged_input_tokens']
        try:
            with app_session(task, case, 1100 + slot_index) as bridge:
                before = settled_oracle(case, 'before')
                summary['oracle_before'] = before
                if before['complete'] is not False:
                    raise ValueError('Initial task is not independently established as unsatisfied')
                original_request = bridge.request
                latest = {}

                def observed_request(command, **kwargs):
                    response = original_request(command, **kwargs)
                    if response.get('observation') is not None:
                        latest['response'] = response
                    return response

                bridge.request = observed_request
                trace = (case / 'trace.jsonl').open('x')
                (case / 'http').mkdir()
                expected = None
                estimate = None
                prior_request = prior_reply = None
                proofs = []

                def emit(event):
                    nonlocal expected, estimate
                    trace.write(json.dumps({**event, 'elapsed_ms': (time.monotonic() - started) * 1000},
                                           ensure_ascii=False) + '\n')
                    trace.flush()
                    if event['kind'] == 'decision_request':
                        expected = json.dumps(event['request'], ensure_ascii=False,
                                              separators=(',', ':'), allow_nan=False).encode()
                        estimate = event['estimated_prompt_tokens_with_reserve']
                        if tui.decode_request_state(expected) != event['state']:
                            raise ValueError('Actual request failed complete current-state reconstruction')
                        # Reject before TuiPlanner increments calls or enters its
                        # provider-finally accounting for an attempted request.
                        check_input_allowance(ledger['charged_input_tokens'], estimate, 1000000)

                session = requests.Session()
                real_send = session.send

                def capture(prepared, **kwargs):
                    nonlocal prior_request, prior_reply
                    if prepared.body != expected or prepared.url != config.api_url:
                        raise ValueError('Actual HTTP body differs from the recorded model input')
                    if config.api_key.encode() in prepared.body:
                        raise ValueError('Credential must not enter observation data')
                    if any(marker in prepared.body for marker in
                           (b'initial_exact_path', b'oracle_labels', b'desired_checked',
                            b'original_content_preserved', b'positive-control-summary')):
                        raise ValueError('Independent oracle or controller metadata entered model input')
                    # Reserve more than the calibrated tokenizer allowance before
                    # dispatch; no HTTP starts if it could exceed the global cap.
                    check_input_allowance(ledger['charged_input_tokens'], estimate, 1000000)
                    current = json.loads(prepared.body)
                    if prior_request is not None and slot['arm'] != 'snapshot':
                        count = len(prior_request['messages'])
                        if (current['messages'][:count] != prior_request['messages']
                                or current['messages'][count] != {'role': 'assistant', 'content': prior_reply}):
                            raise ValueError('Existing cache-prefix messages changed')
                        proofs.append({'request': summary['provider_calls'], 'exact_prefix': True})
                    number = summary['provider_calls']
                    (case / 'http' / f'{number}-request.json').write_bytes(prepared.body)
                    ledger['provider_attempts'] += 1
                    summary['provider_calls'] += 1
                    tick = time.monotonic()
                    usage = {}
                    response = None
                    try:
                        response = real_send(prepared, **kwargs)
                        (case / 'http' / f'{number}-response.json').write_bytes(
                            response.content.replace(config.api_key.encode(), b'<redacted-key>'))
                        try:
                            body = response.json()
                            usage = body.get('usage') or {}
                            if response.status_code == 200:
                                prior_reply = body['choices'][0]['message']['content']
                        except (ValueError, KeyError, IndexError, TypeError):
                            pass
                        prior_request = current
                        return response
                    finally:
                        actual = usage.get('prompt_tokens')
                        known = type(actual) is int and actual >= 0
                        charge = actual if known else estimate
                        ledger['charged_input_tokens'] += charge
                        ledger['actual_reported_input_tokens'] += actual if known else 0
                        ledger['output_tokens'] += usage.get('completion_tokens') or 0
                        ledger['cache_hit_tokens'] += usage.get('prompt_cache_hit_tokens') or 0
                        ledger['cache_miss_tokens'] += usage.get('prompt_cache_miss_tokens') or 0
                        record = {**slot, 'slot_index': slot_index, 'call_index': number,
                                  'http_status': response.status_code if response is not None else None,
                                  'elapsed_seconds': time.monotonic() - tick,
                                  'input_tokens': actual if known else None,
                                  'charged_input_tokens': charge, 'usage': usage,
                                  'estimated_before_request': estimate}
                        ledger['calls'].append(record)
                        save(case / 'http' / f'{number}-metadata.json', record)
                        save_ledger()

                session.send = capture

                class ResearchPlanner(tui.TuiPlanner):
                    def plan(self, state):
                        transformed = project(state, latest['response']['observation'], slot['arm'])
                        if execution_inventory(transformed) != execution_inventory(state):
                            raise ValueError('Observation control changed current execution inventory')
                        return super().plan(transformed)

                remaining = 1000000 - ledger['charged_input_tokens']
                planner = ResearchPlanner(DeepSeekClient(config, session=session), counter,
                    tui.Budget(6, 100000, min(100000, remaining)), emit=emit,
                    input_encoding='plain', prompt_mode='snapshot' if slot['arm'] == 'snapshot' else 'incremental')
                signal.alarm(240)
                outcome = tui.run_tui(task['goal'], bridge, planner, literals=task['literals'],
                                      max_steps=6, max_actions=6, width=100, height=30, emit=emit)
                signal.alarm(0)
                save(case / 'result.json', outcome)
                after = settled_oracle(case, 'after')
                summary.update(status=outcome['status'], reason=outcome.get('reason') or outcome.get('error'),
                    model_done=outcome['status'] == 'model_completed',
                    independent_task_completion=after['complete'], oracle_after=after,
                    gui_operation_attempts=outcome['gui_operation_attempts'])
                save(case / 'prefix-proofs.json', proofs)
        except Exception as error:
            summary.update(status='harness_or_environment_error',
                           error=str(error).replace(config.api_key, '<redacted-key>'))
        finally:
            signal.alarm(0)
            if trace:
                trace.close()
            if session:
                session.close()
        summary.update(provider_calls=ledger['provider_attempts'] - call_start,
                       input_tokens=ledger['charged_input_tokens'] - spent_start,
                       output_tokens=planner.output_tokens if planner else 0,
                       wall_seconds=time.monotonic() - started)
        save(case / 'summary.json', summary)
        ledger['runs'].append(summary)
        save_ledger()
        print(json.dumps({key: value for key, value in summary.items()
                          if key not in ('oracle_before', 'oracle_after')}, ensure_ascii=False), flush=True)
    save(root / 'model-summary.json', ledger)
    print(json.dumps({'finished_slots': len(ledger['runs']),
                      'charged_input_tokens': ledger['charged_input_tokens'],
                      'provider_attempts': ledger['provider_attempts']}, ensure_ascii=False), flush=True)


if __name__ == '__main__':
    main()
