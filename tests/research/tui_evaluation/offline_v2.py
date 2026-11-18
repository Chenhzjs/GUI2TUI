"""No-network, actual current-planner request audit over frozen Rust responses."""
import argparse
import copy
import json
from pathlib import Path
from unittest.mock import patch

import requests as http_requests

import jev_anything.tui as tui
from jev_anything.deepseek import DeepSeekConfig
from controls_v2 import ARMS, COMMON_INSTRUCTION, audit, digest, project


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open('x') as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2, allow_nan=False)


def trajectory(responses, goal, literals, destination):
    """Stub plans test transport only; never choose or execute a GUI action."""
    rows = []
    fixed_prefix = None
    system = tui.SYSTEM.replace(
        'Use the actual partial Human TUI, public state, exact current operation IDs,',
        'Use the supplied public interface, public state, exact current operation IDs,')
    system += '\n' + COMMON_INSTRUCTION
    for arm in ARMS:
        requests = []

        class Stub:
            config = DeepSeekConfig(api_key='offline-placeholder', model='UNSELECTED-offline-only')
            metadata = {}
            assistant_content = ' {"kind": "observe", "reason": "offline transport stub"} '

            def complete_json(self, raw):
                # These are the exact bytes handed to the provider method.
                requests.append(raw)
                return json.loads(self.assistant_content)

        client = Stub()
        planner = tui.TuiPlanner(client, lambda raw: 0, tui.Budget(100, 10**9, 10**9))
        history = []
        prior = None
        checks = []
        with patch.object(tui, 'SYSTEM', system), patch.object(
                tui, 'PROMPT_VERSION', tui.PROMPT_VERSION + '-study-interfaces-v2'):
            for index, response in enumerate(responses):
                state = tui.model_state(goal, response, literals, history)
                value = project(state, response, arm)
                proof = audit(state, response, value, arm)
                plan = planner.plan(value)
                raw = requests[-1]
                prepared = http_requests.Request('POST', client.config.api_url,
                                                 data=raw).prepare()
                if prepared.body != raw:
                    raise ValueError('Prepared HTTP body differs from planner bytes')
                if tui.decode_request_state(raw) != value:
                    raise ValueError('Actual request does not reconstruct full current state')
                request = json.loads(raw)
                prefix = request['messages'][:2]
                if fixed_prefix is None:
                    fixed_prefix = prefix
                if prefix != fixed_prefix:
                    raise ValueError('Common fixed task/system prefix differs')
                if prior is not None:
                    count = len(prior['messages'])
                    if request['messages'][:count] != prior['messages']:
                        raise ValueError('Old request prefix changed')
                    if request['messages'][count] != {'role': 'assistant', 'content': client.assistant_content}:
                        raise ValueError('Raw assistant reply not retained')
                folder = destination / arm
                save(folder / f'{index}-state.json', value)
                save(folder / f'{index}-audit.json', proof)
                with (folder / f'{index}-request.json').open('xb') as stream:
                    stream.write(raw)
                # No inference of provider tokens, cache hits or bills.
                checks.append({'index': index, 'request_bytes': len(raw),
                               'locally_prepared_HTTP_body_exact': True,
                               'reconstructed_state_sha256': digest(value),
                               'complete_reconstruction': True,
                               'old_messages_and_raw_assistant_exact': prior is not None})
                history.append({'plan': copy.deepcopy(plan), 'offline_only': True})
                prior = request
        rows.append({'arm': arm, 'checks': checks, 'provider_HTTP_calls': 0,
                     'model_decisions': 0, 'GUI_writes': 0})
    result = {'rows': rows, 'common_fixed_task_prefix_sha256': digest(fixed_prefix),
              'base_prompt_version': tui.PROMPT_VERSION,
              'study_prompt_version': tui.PROMPT_VERSION + '-study-interfaces-v2',
              'study_system_sha256': digest(system),
              'provider_HTTP_calls': 0, 'not_model_or_human_efficacy': True,
              'rq1_equal_information_established': False}
    save(destination / 'summary.json', result)
    return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--responses', type=Path, nargs='+', required=True)
    parser.add_argument('--goal', required=True)
    parser.add_argument('--literal', action='append', default=[])
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    if args.output.exists():
        parser.error('Output must be a new evidence directory')
    trajectory([json.loads(p.read_text()) for p in args.responses], args.goal, args.literal, args.output)
