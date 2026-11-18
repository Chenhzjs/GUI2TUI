import copy
import unittest
from oracle_v2 import evaluate


class IndependentOracleTests(unittest.TestCase):
    def setUp(self):
        self.task = {'editor': True, 'oracle': 'toggle', 'initial_text': 'body\n',
                     'oracle_labels': ['Word Wrap'], 'desired_checked': True}
        self.snapshot = {'application_registered': True, 'errors': [], 'rows': [
            {'path': 'frame', 'role': 'frame', 'showing': True},
            {'path': 'body', 'role': 'text', 'showing': True, 'editable': True, 'text': 'body\n',
             'parents': [{'path': 'frame', 'role': 'frame'}]},
            {'path': 'wrap', 'role': 'check menu item', 'label': 'Word Wrap', 'checked': False}]}

    def test_exact_anchored_effect_and_preservation(self):
        # An unrelated public top-level utility window is not the owner.
        self.snapshot['rows'].append({'path': 'utility', 'role': 'frame', 'showing': True})
        before = evaluate(self.task, self.snapshot)
        self.assertIs(before['complete'], False)
        self.snapshot['rows'][2]['checked'] = True
        self.assertIs(evaluate(self.task, self.snapshot, before['anchor'])['complete'], True)
        self.snapshot['rows'][1]['text'] = 'changed'
        self.assertIs(evaluate(self.task, self.snapshot, before['anchor'])['complete'], False)

    def test_missing_partial_failed_reads_stay_unknown(self):
        anchor = evaluate(self.task, self.snapshot)['anchor']
        for mode in ('missing', 'partial', 'error'):
            snapshot = copy.deepcopy(self.snapshot)
            if mode == 'missing': snapshot['rows'].pop()
            if mode == 'partial': snapshot['rows'][1]['descendant_coverage'] = 'partial_provider_managed'
            if mode == 'error': snapshot['errors'].append('failed text read')
            self.assertIsNone(evaluate(self.task, snapshot, anchor)['complete'])

    def test_final_literal_exact_no_newline_or_whitespace_normalization(self):
        task = {**self.task, 'oracle': 'document_exact', 'literals': ['  final\n']}
        anchor = evaluate(task, self.snapshot)['anchor']
        self.snapshot['rows'][1]['text'] = 'final'
        self.assertIs(evaluate(task, self.snapshot, anchor)['complete'], False)
        self.snapshot['rows'][1]['text'] = '  final\n'
        self.assertIs(evaluate(task, self.snapshot, anchor)['complete'], True)
