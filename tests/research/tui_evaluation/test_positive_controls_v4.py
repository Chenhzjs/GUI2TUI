import copy
import unittest

from positive_controls_v4 import candidates, choose


class PositiveControlsV4Tests(unittest.TestCase):
    def test_toggle_not_lost_to_focus_or_old_activation_whitelist(self):
        task = {'oracle': 'toggle', 'oracle_labels': ['Setting']}
        response = {'observation': {'nodes': [{'id': 1, 'label': 'Setting', 'native_role': 'check box'}],
                                   'operations': [
                                       {'id': 'toggle', 'target': 1, 'kind': 'action', 'name': 'Toggle', 'agent_invocable': True},
                                       {'id': 'focus', 'target': 1, 'kind': 'action', 'name': 'SetFocus', 'agent_invocable': True}]}}
        self.assertEqual([o['id'] for o in candidates(task, response)], ['toggle'])
        self.assertEqual(choose(task, response)['id'], 'toggle')
        other = copy.deepcopy(response['observation']['operations'][0]); other['id'] = 'other'; other['name'] = 'Press'
        response['observation']['operations'].append(other)
        self.assertIsNone(choose(task, response))
        response['observation']['operations'] = [{'id': 'unnamed', 'target': 1, 'kind': 'action', 'agent_invocable': True}]
        self.assertEqual(candidates(task, response), [])
