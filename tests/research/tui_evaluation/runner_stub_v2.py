"""Exercise the REAL TUI loop with frozen responses and a no-network client.

This deliberately does not test model choices, live execution, or task success.
"""
import copy
import json
from unittest.mock import patch

import requests
import jev_anything.tui as tui
from jev_anything.deepseek import DeepSeekConfig
from controls_v2 import ARMS, COMMON_INSTRUCTION, audit, project
from offline_v2 import save


def check(response, goal, literals, output):
    rows = []
    prefix = None
    system = tui.SYSTEM.replace(
        'Use the actual partial Human TUI, public state, exact current operation IDs,',
        'Use the supplied public interface, public state, exact current operation IDs,') + '\n' + COMMON_INSTRUCTION
    for arm in ARMS:
        raw_requests = []
        proofs = []

        class Bridge:
            def request(self, command, **kwargs):
                if command != 'observe_tui_text':
                    raise AssertionError('Stub must not execute or navigate the GUI')
                return copy.deepcopy(response)

        class Client:
            config = DeepSeekConfig(api_key='offline-placeholder', model='UNSELECTED-offline-only')
            metadata = {}
            assistant_content = ''

            def complete_json(self, raw):
                raw_requests.append(raw)
                plan = {'kind': 'observe' if len(raw_requests) == 1 else 'abstain'}
                self.assistant_content = ' ' + json.dumps(plan) + ' '
                return plan

        class Planner(tui.TuiPlanner):
            def plan(self, state):
                value = project(state, response, arm)
                proofs.append(audit(state, response, value, arm))
                return super().plan(value)

        def emit(event):
            if event['kind'] == 'decision_request':
                raw = json.dumps(event['request'], ensure_ascii=False, separators=(',', ':')).encode()
                if tui.decode_request_state(raw) != event['state']:
                    raise ValueError('Actual runner state reconstruction failed')
                for key in ('human_interaction', 'observation_progress', 'operation_budget_remaining'):
                    if key not in event['state']:
                        raise ValueError('Real loop field missing from request')

        with patch.object(tui, 'SYSTEM', system), patch.object(
                requests.sessions.Session, 'send', side_effect=AssertionError('No HTTP authorized')):
            planner = Planner(Client(), lambda raw: 0, tui.Budget(2, 10**9, 10**9), emit=emit)
            outcome = tui.run_tui(goal, Bridge(), planner, literals=literals,
                                  max_steps=2, max_actions=8, width=100, height=30)
        for i, raw in enumerate(raw_requests):
            current = json.loads(raw)
            if prefix is None:
                prefix = current['messages'][:2]
            assert current['messages'][:2] == prefix
            decoded = tui.decode_request_state(raw)
            if i:
                previous = json.loads(raw_requests[i-1])
                assert current['messages'][:len(previous['messages'])] == previous['messages']
                assert current['messages'][len(previous['messages'])] == {
                    'role': 'assistant', 'content': ' {"kind": "observe"} '}
            folder = output / arm
            save(folder / f'{i}-proof.json', proofs[i])
            save(folder / f'{i}-state.json', decoded)
            with (folder / f'{i}-request.json').open('xb') as stream:
                stream.write(raw)
        assert outcome['gui_operation_attempts'] == 0
        rows.append({'arm': arm, 'stub_calls': len(raw_requests), 'loop_compatible': True,
                     'all_loop_fields_reconstructed': True, 'GUI_writes': 0, 'provider_HTTP_calls': 0})
    save(output / 'summary.json', {'rows': rows, 'not_model_results': True})
    return rows
