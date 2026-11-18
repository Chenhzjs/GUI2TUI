import unittest
import tempfile
from pathlib import Path

from paired_v5 import Ledger, CONTEXT_RESERVE, require_approval, schedule, save_raw
from jev_anything.tui import BudgetExceeded


class PairedV5Tests(unittest.TestCase):
    def test_malformed_usage_still_charges_reservation_and_stops(self):
        ledger = Ledger({'new_input_tokens': 2 * CONTEXT_RESERVE, 'new_output_tokens': 3000, 'USD_upper_bound': 5})
        ledger.finish(ledger.reserve(768), ['invalid'], 'model-A', {})
        self.assertEqual(ledger.input, CONTEXT_RESERVE)
        self.assertEqual(len(ledger.calls), 1)
        self.assertFalse(ledger.calls[0]['usage_known'])
        self.assertIsNotNone(ledger.stop)

    def test_request_wire_bytes_are_preserved_without_pretty_reserialization(self):
        raw = '{"content":"原文  ","escaped":"a\\nb"}'.encode()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'request.json'
            save_raw(path, raw)
            self.assertEqual(path.read_bytes(), raw)
            with self.assertRaises(FileExistsError): save_raw(path, b'overwrite')

    def test_missing_or_changed_budget_approval_fails_closed(self):
        protocol = {'proposal_model': 'candidate', 'proposal_budget': {'new_input_tokens': 1}}
        good = {'approved': True, 'protocol_sha256': 'p', 'freeze_sha256': 'f',
                'model': 'candidate', 'new_budget': protocol['proposal_budget'], 'user_authorization_record': 'explicit user approval'}
        require_approval(good, protocol, 'p', 'f')
        for a in [None, {**good, 'approved': False}, {**good, 'new_budget': {'new_input_tokens': 2}},
                  {**good, 'freeze_sha256': 'old'}, {**good, 'user_authorization_record': ''}]:
            with self.assertRaises(ValueError): require_approval(a, protocol, 'p', 'f')

    def test_budget_rejection_does_not_count_unsent_provider_call(self):
        ledger = Ledger({'new_input_tokens': CONTEXT_RESERVE - 1, 'new_output_tokens': 768, 'USD_upper_bound': 1})
        with self.assertRaises(BudgetExceeded): ledger.reserve(768)
        self.assertEqual(ledger.calls, [])
        self.assertEqual(ledger.input, 0)

    def test_usage_and_identity_unknown_stop_without_renewing_allowance(self):
        ledger = Ledger({'new_input_tokens': 3 * CONTEXT_RESERVE, 'new_output_tokens': 3000, 'USD_upper_bound': 5})
        reservation = ledger.reserve(768)
        ledger.finish(reservation, {'prompt_tokens': 123, 'completion_tokens': 4,
                                    'prompt_cache_hit_tokens': 100}, 'model-A', {})
        self.assertEqual(ledger.input, 123)
        ledger.finish(ledger.reserve(768), {}, 'model-A', {})
        self.assertEqual(ledger.input, CONTEXT_RESERVE + 123)
        with self.assertRaises(BudgetExceeded): ledger.reserve(768)
        other = Ledger(ledger.limits)
        other.finish(other.reserve(768), {'prompt_tokens': 1, 'completion_tokens': 1}, 'model-A', {})
        other.finish(other.reserve(768), {'prompt_tokens': 1, 'completion_tokens': 1}, 'model-B', {})
        self.assertEqual(other.stop, 'provider_response_model_changed')

    def test_schedule_keeps_all_tasks_and_balances_six_orders(self):
        tasks = [{'id': str(i)} for i in range(24)]
        arms = ['tui', 'structured', 'full']
        slots = schedule(tasks, arms)
        self.assertEqual(len(slots), 72)
        orders = [tuple(r['arm'] for r in slots[i:i + 3]) for i in range(0, 72, 3)]
        self.assertEqual(len(set(orders)), 6)
        self.assertEqual({orders.count(o) for o in orders}, {4})
        self.assertEqual(slots, schedule(tasks, arms))
