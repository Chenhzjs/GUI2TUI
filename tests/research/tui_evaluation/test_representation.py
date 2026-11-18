import copy
import unittest

from representation import ARMS, execution_inventory, project


class RepresentationTests(unittest.TestCase):
    def setUp(self):
        self.doc = {'nodes': [{'id': 1, 'parent': None},
                              {'id': 2, 'parent': 1, 'label': 'public'},
                              {'id': 3, 'parent': 1, 'label': 'offscreen'}],
                    'regions': {'source_nodes': [2]}, 'commands': {},
                    'choices': [], 'scopes': [], 'relations': [
                        {'source': 2, 'status': 'unavailable', 'edges': []}],
                    'boundary_references': [],
                    'future_extension': {'full_tail': 'retained'}}
        self.state = {'tui_view': {'text': 'Public TUI', 'reader': None,
                                  'visible_bindings': [{'target': 2, 'operations': [
                                      {'id': 'op-1', 'target': 2}]}]},
                      'visible_public_state': [{'id': 2, 'states': ['Checked']}],
                      'recent_operation_readbacks': [],
                      'history': [{'receipt': {'effect': 'unknown'}}],
                      'literals': ['  exact  ']}

    def test_all_controls_keep_current_execution_history_and_literals_exact(self):
        state, document = copy.deepcopy(self.state), copy.deepcopy(self.doc)
        for arm in ARMS:
            value = project(self.state, self.doc, arm)
            self.assertEqual(execution_inventory(value), execution_inventory(state))
            self.assertEqual(value['history'], state['history'])
            self.assertEqual(value['literals'], state['literals'])
        self.assertEqual(self.state, state)
        self.assertEqual(self.doc, document)

    def test_full_evidence_retains_unknown_extensions_and_structured_uses_rust_products(self):
        full = project(self.state, self.doc, 'full_evidence')
        self.assertEqual(full['full_public_document'], self.doc)
        structured = project(self.state, self.doc, 'structured')['structured_presentation']
        self.assertEqual(structured['regions'], self.doc['regions'])
        self.assertEqual([n['id'] for n in structured['target_sources_and_ancestors']], [1, 2])
        self.assertEqual(structured['public_relation_records'], self.doc['relations'])

    def test_aux_ablation_does_not_erase_receipts_or_add_any_operation(self):
        value = project(self.state, self.doc, 'no_aux')
        self.assertNotIn('visible_public_state', value)
        self.assertNotIn('recent_operation_readbacks', value)
        self.assertEqual(value['history'], self.state['history'])
        self.state['tui_view']['reader'] = {'root': 2}
        self.assertEqual(project(self.state, self.doc, 'structured')['tui_view']['text'], 'Public TUI')


if __name__ == '__main__':
    unittest.main()
