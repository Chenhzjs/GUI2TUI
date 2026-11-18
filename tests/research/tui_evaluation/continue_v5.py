"""Explicitly resume only untouched primary slots, with the prior budget carried.

The base runner, model input, client, limits and oracle are unchanged. Full
document and every condition that previously dispatched HTTP are excluded.
"""
import argparse
import copy
import json
from pathlib import Path

import paired_v5 as base

PRIMARY = ('shared_tui_v2', 'structured_navigation_v2')


def untouched_primary_slots(summary):
    keys = [(r['task'], r['arm']) for r in summary['rows']]
    if len(keys) != len(set(keys)):
        raise ValueError('Duplicate prior condition identity')
    return [{'task': row['task'], 'arm': row['arm'], 'repeat': row['repeat'], 'origin_slot_index': i}
            for i, row in enumerate(summary['rows'])
            if row['arm'] in PRIMARY and row['provider_HTTP_calls'] == 0
            and row['status'] == 'not_attempted_batch_stop']


class CarriedLedger(base.Ledger):
    def __init__(self, limits, prior):
        super().__init__(limits)
        self.input = prior['charged_input_tokens']
        self.output = prior['charged_output_tokens']
        self.usd = prior['conservative_USD_envelope']
        self.response_model = prior['response_model']
        self.carry = {'input_tokens': self.input, 'output_tokens': self.output,
                      'USD_envelope': self.usd, 'HTTP_attempts': len(prior['calls']),
                      'stop_in_prior_segment': prior['stop']}
        if (type(self.input) is not int or self.input < 0 or type(self.output) is not int or self.output < 0
                or self.usd < 0 or not self.response_model):
            raise ValueError('Invalid carried ledger; no new dispatch')
        # Only the new segment's calls are appended. The cumulative fields above
        # retain every old charge, including the unknown request reservation.

    def value(self):
        value = super().value()
        value.update(carried=self.carry, manual_continuation_not_budget_reset=True,
                     segment_input_tokens=self.input - self.carry['input_tokens'],
                     segment_output_tokens=self.output - self.carry['output_tokens'],
                     segment_USD_envelope=self.usd - self.carry['USD_envelope'])
        return value


def main():
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument('--evidence', type=Path, required=True)
    args, _ = parser.parse_known_args()
    root = args.evidence.resolve()
    plan = json.loads((root / 'continuation-plan.json').read_text())
    if base.digest_file(base.__file__) != plan['base_runner_sha256']:
        raise ValueError('Base runner changed')
    prior_path = Path(plan['prior_summary'])
    if base.digest_file(prior_path) != plan['prior_summary_sha256']:
        raise ValueError('Prior outcome/ledger changed')
    prior = json.loads(prior_path.read_text())
    selected = untouched_primary_slots(prior)
    if selected != plan['selected_slots'] or prior['ledger'] != plan['prior_ledger']:
        raise ValueError('Unrun-only schedule or carried budget changed')
    original_schedule, original_ledger = base.schedule, base.Ledger
    try:
        def selected_schedule(tasks, arms):
            original = original_schedule(tasks, arms)
            for slot in selected:
                old = original[slot['origin_slot_index']]
                if any(old[k] != slot[k] for k in ('task', 'arm', 'repeat')):
                    raise ValueError('Original condition order changed')
            return copy.deepcopy(selected)
        base.schedule = selected_schedule
        base.Ledger = lambda limits: CarriedLedger(limits, prior['ledger'])
        base.main()
    finally:
        base.schedule, base.Ledger = original_schedule, original_ledger


if __name__ == '__main__':
    main()
