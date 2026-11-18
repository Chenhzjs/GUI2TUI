import unittest

from jev_anything.deepseek import DeepSeekConfig
from jev_anything.tui import BudgetExceeded, TuiPlanner
from run import check_input_allowance


class BudgetTests(unittest.TestCase):
    def test_global_rejection_keeps_unsent_request_out_of_provider_accounting(self):
        class Client:
            config = DeepSeekConfig(api_key='unit-only-key')
            called = False

            def complete_json(self, raw):
                self.called = True
                raise AssertionError('No dispatch is allowed')

        client = Client()
        saved = []

        def emit(event):
            saved.append(event)
            if event['kind'] == 'decision_request':
                check_input_allowance(999000, event['estimated_prompt_tokens_with_reserve'], 1000000)

        planner = TuiPlanner(client, lambda raw: 1000, emit=emit)
        with self.assertRaises(BudgetExceeded):
            planner.plan({'history': [], 'tui_view': {}})
        self.assertFalse(client.called)
        self.assertEqual(planner.calls, 0)
        self.assertEqual(planner.input_tokens, 0)
        self.assertEqual([event['kind'] for event in saved], ['decision_request'])
