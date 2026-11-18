import copy
import unittest
from oracle_v3 import evaluate


class OracleV3Tests(unittest.TestCase):
    def setUp(self):
        self.task = {'editor': True, 'oracle': 'toggle', 'feature': 'wrap',
                     'initial_text': 'file\n', 'initial_public_text': 'file',
                     'oracle_labels': ['Word Wrap'], 'desired_checked': True}
        self.snapshot = {'application_registered': True, 'errors': [], 'rows': [
            {'path': 'frame', 'role': 'frame', 'showing': True},
            {'path': 'body', 'role': 'text', 'showing': True, 'editable': True, 'text': 'file',
             'parents': [{'path': 'frame', 'role': 'frame'}]},
            {'path': 'option', 'role': 'menu item', 'label': 'Word Wrap   ', 'checked': True,
             'parents': [{'path': 'frame', 'role': 'frame'}]}]}

    def test_generic_role_and_label_padding_do_not_discard_positive_truth(self):
        self.assertIs(evaluate(self.task, self.snapshot)['complete'], True)
        self.snapshot['rows'][2]['checked'] = False
        self.assertIsNone(evaluate(self.task, self.snapshot)['complete'])

    def test_initial_public_text_is_frozen_but_final_literal_remains_exact(self):
        task = {**self.task, 'oracle': 'document_exact', 'literals': ['  final\n']}
        before = evaluate(task, self.snapshot)
        self.assertIs(before['complete'], False)
        self.snapshot['rows'][1]['text'] = '  final'
        self.assertIs(evaluate(task, self.snapshot, before['anchor'])['complete'], False)
        self.snapshot['rows'][1]['text'] = '  final\n'
        self.assertIs(evaluate(task, self.snapshot, before['anchor'])['complete'], True)

    def test_visibility_and_failed_reads_or_wrong_owner(self):
        task = {**self.task, 'feature': 'status', 'desired_checked': False}
        surface = {'path': 'bar', 'role': 'status bar', 'showing': True,
                   'parents': [{'path': 'frame', 'role': 'frame'}]}
        self.snapshot['rows'].append(surface)
        before = evaluate(task, self.snapshot)
        self.assertIs(before['complete'], False)
        surface['showing'] = False
        self.assertIs(evaluate(task, self.snapshot, before['anchor'])['complete'], True)
        for alteration in ('failure', 'partial', 'missing_body'):
            snapshot = copy.deepcopy(self.snapshot)
            if alteration == 'failure': snapshot['errors'] = ['read failed']
            if alteration == 'partial': snapshot['rows'][1]['descendant_coverage'] = 'partial'
            if alteration == 'missing_body': snapshot['rows'].pop(1)
            self.assertIsNone(evaluate(task, snapshot, before['anchor'])['complete'])
        self.snapshot['rows'][2]['parents'] = [{'path': 'other', 'role': 'frame'}]
        self.assertIsNone(evaluate(task, self.snapshot)['complete'])
