import unittest
from continue_v5 import untouched_primary_slots, CarriedLedger


class ContinuationTests(unittest.TestCase):
    def test_only_unattempted_primary_conditions_are_selected(self):
        def row(task, arm, calls, status):
            return {'task': task, 'arm': arm, 'repeat': 1, 'provider_HTTP_calls': calls, 'status': status}
        data = {'rows': [row('a', 'shared_tui_v2', 1, 'failed'),
                         row('a', 'structured_navigation_v2', 0, 'not_attempted_batch_stop'),
                         row('a', 'full_document_v2', 0, 'not_attempted_batch_stop'),
                         row('b', 'shared_tui_v2', 0, 'not_run_qualification')]}
        self.assertEqual(untouched_primary_slots(data), [
            {'task': 'a', 'arm': 'structured_navigation_v2', 'repeat': 1, 'origin_slot_index': 1}])

    def test_unknown_charge_is_carried_without_replaying_prior_calls(self):
        prior = {'charged_input_tokens': 5394671, 'charged_output_tokens': 2851,
                 'conservative_USD_envelope': 1.6218225, 'response_model': 'deepseek-flash',
                 'calls': [None] * 69, 'stop': 'provider_usage_unknown_or_outside_reservation'}
        ledger = CarriedLedger({'new_input_tokens': 20000000, 'new_output_tokens': 500000, 'USD_upper_bound': 7}, prior)
        self.assertEqual(ledger.input, 5394671)
        self.assertEqual(ledger.calls, [])
        self.assertIsNone(ledger.stop)
        ledger.finish(ledger.reserve(768), {'prompt_tokens': 100, 'completion_tokens': 5}, 'deepseek-flash', {})
        self.assertEqual(ledger.input, 5394771)
        self.assertEqual(ledger.value()['carried']['HTTP_attempts'], 69)
        self.assertEqual(ledger.value()['segment_input_tokens'], 100)
        self.assertEqual(prior['charged_input_tokens'], 5394671)
