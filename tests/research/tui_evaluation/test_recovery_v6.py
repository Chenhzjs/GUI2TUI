import json
from pathlib import Path
import tempfile
import unittest

from paired_v5 import CONTEXT_RESERVE, Ledger
from retry_policy_v6 import RetryLedger
from visual_review_v1 import make_case, reviewed, SETTING_CHECK, PRESERVE_CHECK
from jev_anything.tui import BudgetExceeded


class RecoveryAccountingTests(unittest.TestCase):
    def test_trial_reservation_stop_does_not_block_next_trial_but_global_does(self):
        from paired_v5 import mark_reservation_stop
        limits={'new_input_tokens':4_000_000,'new_output_tokens':10000,'USD_upper_bound':7}
        ledger=RetryLedger(limits,per_trial_input_limit=CONTEXT_RESERVE)
        ledger.begin_trial('first');ledger.trial_input=1
        with self.assertRaises(BudgetExceeded):ledger.reserve(768)
        mark_reservation_stop(ledger)
        self.assertIsNone(ledger.stop)
        ledger.begin_trial('second');self.assertIsNotNone(ledger.reserve(768))
        ledger.input=4_000_000
        with self.assertRaises(BudgetExceeded):ledger.reserve(768)
        mark_reservation_stop(ledger)
        self.assertEqual(ledger.stop,'new_batch_budget_limit')

    def test_postfix_selector_keeps_all_false_and_unknown_without_retrying_successes(self):
        from paired_v7 import select_issues
        rows=[{'task':'a','arm':'shared_tui_v2','independent_completion_with_GUI':False},
              {'task':'b','arm':'structured_navigation_v2','independent_completion_with_GUI':None},
              {'task':'c','arm':'shared_tui_v2','independent_completion_with_GUI':True}]
        selected=select_issues(rows)
        self.assertEqual([r['task'] for r in selected],['a','b'])
        selected[0]['task']='changed';self.assertEqual(rows[0]['task'],'a')
        with self.assertRaises(ValueError):select_issues(rows+[rows[0]])

    def test_unknown_retry_keeps_full_charge_and_stops_at_the_declared_limit(self):
        ledger = RetryLedger({'new_input_tokens': 5_000_000, 'new_output_tokens': 10000, 'USD_upper_bound': 7})
        for i in range(3):
            ledger.finish(ledger.reserve(768), {}, None, {'HTTP_status': None, 'attempt': i})
        self.assertEqual(ledger.input, 3 * CONTEXT_RESERVE)
        self.assertEqual(ledger.output, 3 * 768)
        self.assertEqual(ledger.stop, 'consecutive_unknown_provider_attempts_exhausted')
        self.assertEqual(len(ledger.calls), 3)
        with self.assertRaises(BudgetExceeded): ledger.reserve(768)
        self.assertFalse(ledger.value()['unknown_reservations_released'])

    def test_carried_budget_model_identity_and_malformed_response_cannot_be_reset(self):
        prior = {'charged_input_tokens':6474805,'charged_output_tokens':3710,
                 'conservative_USD_envelope':1.9468935,'response_model':'deepseek-flash',
                 'stop':'provider_usage_unknown_or_outside_reservation'}
        limits = {'new_input_tokens':20_000_000,'new_output_tokens':500_000,'USD_upper_bound':7}
        with self.assertRaises(ValueError): RetryLedger(limits, prior=prior)
        ledger = RetryLedger(limits, prior=prior, manual_resume=True)
        ledger.finish(ledger.reserve(768), {}, None, {'HTTP_status':None})
        self.assertIsNone(ledger.stop)
        self.assertEqual(ledger.input, 6474805 + CONTEXT_RESERVE)
        ledger.finish(ledger.reserve(768), {'prompt_tokens':10,'completion_tokens':2}, 'another-model', {'HTTP_status':200})
        self.assertEqual(ledger.stop, 'provider_response_model_changed')
        other = RetryLedger(limits)
        other.finish(other.reserve(768), {}, None, {'HTTP_status':200})
        self.assertIsNotNone(other.stop)
        legacy = Ledger(limits)
        legacy.finish(legacy.reserve(768), {}, None, {'HTTP_status':None})
        self.assertIsNotNone(legacy.stop)

    def test_retry_reservation_never_bypasses_the_remaining_total_budget(self):
        ledger = RetryLedger({'new_input_tokens':CONTEXT_RESERVE,'new_output_tokens':768,'USD_upper_bound':1})
        ledger.finish(ledger.reserve(768), {}, None, {'HTTP_status':None})
        self.assertIsNone(ledger.stop)
        with self.assertRaises(BudgetExceeded): ledger.reserve(768)
        self.assertEqual(len(ledger.calls),1)
        other=RetryLedger({'new_input_tokens':10_000_000,'new_output_tokens':10000,'USD_upper_bound':7},
                          per_trial_input_limit=CONTEXT_RESERVE)
        other.begin_trial('first')
        other.finish(other.reserve(768),{},None,{'HTTP_status':None})
        with self.assertRaises(BudgetExceeded):other.reserve(768)
        other.begin_trial('second')
        self.assertIsNotNone(other.reserve(768))


class VisualReviewTests(unittest.TestCase):
    def test_unknown_ax_can_pass_visual_review_without_feeding_images_to_the_agent(self):
        with tempfile.TemporaryDirectory() as folder:
            image=Path(folder)/'actual.png';image.write_bytes(b'\x89PNG\r\n\x1a\nfixture')
            task={'id':'case','feature':'lines','editor':True,'goal':'Show line numbers and preserve exact text'}
            case=make_case(task,{'complete':None,'preserved_public_content':True},image,image,
                           owner_verified=True,isolated_public_fixture=True)
            self.assertIsNone(case['independent_task_completion'])
            result=reviewed(case,reviewer='test fixture only',checks={SETTING_CHECK:True,PRESERVE_CHECK:True},note='Explicit fixture review')
            self.assertTrue(result['independent_task_completion'])
            self.assertIsNone(result['independent_AX']['complete'])
            self.assertFalse(result['Agent_images_or_gold_supplied'])
            image.write_bytes(b'\x89PNG\r\n\x1a\nchanged')
            with self.assertRaises(ValueError): reviewed(case,reviewer='test fixture',checks={SETTING_CHECK:True,PRESERVE_CHECK:True},note='Changed image')

    def test_unread_text_changed_content_and_unknown_visual_checks_do_not_become_success(self):
        with tempfile.TemporaryDirectory() as folder:
            image=Path(folder)/'actual.png';image.write_bytes(b'\x89PNG\r\n\x1a\nfixture')
            task={'id':'case','feature':'lines','editor':True,'goal':'Preserve exact text'}
            for preserved,expected in [(None,None),(False,False)]:
                case=make_case(task,{'complete':None,'preserved_public_content':preserved},image,image,
                               owner_verified=True,isolated_public_fixture=True)
                result=reviewed(case,reviewer='test fixture',checks={SETTING_CHECK:True,PRESERVE_CHECK:True},note='Only setting is visible')
                self.assertIs(result['independent_task_completion'],expected)
            with self.assertRaises(ValueError): make_case(task,{},image,image,owner_verified=True,
                                                          isolated_public_fixture=True,contains_protected_content=True)
            with self.assertRaises(ValueError): make_case({**task,'feature':'replace'},{},image,image,
                                                          owner_verified=True,isolated_public_fixture=True)
