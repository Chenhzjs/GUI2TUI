import copy
import unittest

from oracle_v4 import evaluate


class OracleV4Tests(unittest.TestCase):
    def setUp(self):
        self.task = {'editor': True, 'oracle': 'toggle', 'feature': 'wrap',
                     'initial_text': 'exact\n', 'oracle_labels': ['Word Wrap'], 'desired_checked': True}
        self.snapshot = {'pid': 12, 'application_registered': True, 'errors': [], 'rows': [
            {'path': 'frame', 'role': 'frame', 'showing': True},
            {'path': 'body', 'role': 'text', 'showing': True, 'editable': True, 'text': 'exact\n',
             'text_default_attributes': {'wrap-mode': 'none'},
             'parents': [{'path': 'frame', 'role': 'frame'}]}]}
        self.rule = {'kind': 'text_default_attribute', 'key': 'wrap-mode',
                     'true_values': ['word_char'], 'false_values': ['none']}

    def test_attributes_are_independent_of_menu_checked_and_preserve_anchors(self):
        before = evaluate(self.task, self.snapshot, rule=self.rule)
        self.assertIs(before['complete'], False)
        self.snapshot['rows'][1]['text_default_attributes']['wrap-mode'] = 'word_char'
        self.assertIs(evaluate(self.task, self.snapshot, before['anchor'], self.rule)['complete'], True)
        self.snapshot['rows'][1]['text'] = 'exact'
        self.assertIs(evaluate(self.task, self.snapshot, before['anchor'], self.rule)['complete'], False)

    def test_failed_partial_unknown_attribute_and_changed_process_stay_unknown(self):
        before = evaluate(self.task, self.snapshot, rule=self.rule)
        for change in ('errors', 'partial', 'attribute', 'pid', 'body', 'rule'):
            s = copy.deepcopy(self.snapshot); rule = copy.deepcopy(self.rule)
            if change == 'errors': s['errors'] = ['failed']
            if change == 'partial': s['rows'][1]['descendant_coverage'] = 'partial'
            if change == 'attribute': s['rows'][1]['text_default_attributes']['wrap-mode'] = 'unrecognized'
            if change == 'pid': s['pid'] = 13
            if change == 'body': s['rows'].pop(1)
            if change == 'rule': rule['true_values'] = ['none']
            self.assertIsNone(evaluate(self.task, s, before['anchor'], rule)['complete'], change)

    def test_new_settings_source_needs_exact_current_dialog_and_uniqueness(self):
        rule = {'kind': 'checked_dialog', 'dialog_label': 'Preferences', 'labels': ['Display line numbers']}
        before = evaluate(self.task, self.snapshot, rule=rule)
        self.assertIsNone(before['complete'])
        self.snapshot['rows'] += [
            {'path': 'prefs', 'role': 'dialog', 'label': 'Preferences', 'showing': True},
            {'path': 'check', 'role': 'check box', 'label': 'Display line numbers', 'showing': True,
             'checked': True, 'parents': [{'path': 'prefs', 'role': 'dialog'}]}]
        self.assertIs(evaluate(self.task, self.snapshot, before['anchor'], rule)['complete'], True)
        self.snapshot['rows'].append(copy.deepcopy(self.snapshot['rows'][-1]))
        self.assertIsNone(evaluate(self.task, self.snapshot, before['anchor'], rule)['complete'])

    def test_fullscreen_requires_successful_exact_same_window_independent_properties(self):
        task = {**self.task, 'feature': 'fullscreen'}
        rule = {'kind': 'external_window_fullscreen'}
        external = {'source': 'read-only public X11 EWMH', 'exact_process_id': 12,
                    'clients': {'exit': 0}, 'unique_owning_window': True, 'windows': [
                        {'window': '0x123', 'pid_property': {'exit': 0, 'stdout': '_NET_WM_PID(CARDINAL) = 12\n'},
                         'state_property': {'exit': 0, 'stdout': '_NET_WM_STATE(ATOM) = \n'}}]}
        before = evaluate(task, self.snapshot, rule=rule, external=external)
        self.assertIs(before['complete'], False)
        external['windows'][0]['state_property']['stdout'] = '_NET_WM_STATE(ATOM) = _NET_WM_STATE_FULLSCREEN\n'
        self.assertIs(evaluate(task, self.snapshot, before['anchor'], rule, external)['complete'], True)
        for change in ('missing_property', 'failed', 'window', 'pid'):
            e = copy.deepcopy(external)
            if change == 'missing_property': e['windows'][0]['state_property']['stdout'] = 'not found'
            if change == 'failed': e['windows'][0]['state_property']['exit'] = 1
            if change == 'window': e['windows'][0]['window'] = '0x456'
            if change == 'pid': e['exact_process_id'] = 13
            self.assertIsNone(evaluate(task, self.snapshot, before['anchor'], rule, e)['complete'], change)
        self.assertIsNone(evaluate(task, self.snapshot, before['anchor'], rule)['complete'])

    def test_status_setting_false_does_not_override_visible_status_surface(self):
        task = {**self.task, 'feature': 'status', 'desired_checked': False}
        rule = {'kind': 'surface_visibility', 'role': 'status bar'}
        self.snapshot['rows'].append({'path': 'bar', 'role': 'status bar', 'showing': True,
                                      'parents': [{'path': 'frame', 'role': 'frame'}]})
        before = evaluate(task, self.snapshot, rule=rule)
        self.assertIs(before['complete'], False)
        self.snapshot['rows'][-1]['showing'] = False
        self.assertIs(evaluate(task, self.snapshot, before['anchor'], rule)['complete'], True)
