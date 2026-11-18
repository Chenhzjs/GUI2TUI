import copy
import unittest

from controls_v2 import ARMS, audit, leaves, project, require_rq1
from jev_anything.tui import DOCUMENT_VERSION, VIEW_VERSION, model_state, validate_plan


class ControlsV2Tests(unittest.TestCase):
    def setUp(self):
        self.doc = {'version': DOCUMENT_VERSION, 'session': 's', 'generation': 1,
                    'observation_id': 1, 'interaction_scope': 1,
                    'nodes': [{'id': 1, 'parent': None},
                              {'id': 2, 'parent': 1, 'description': 'public description'},
                              {'id': 3, 'parent': 1, 'value': 'offscreen tail'}],
                    'operations': [{'id': 'op-1', 'target': 2, 'agent_invocable': True,
                                    'parameter_domain': {'kind': 'text'}}],
                    'text_payloads': [{'source': 2, 'read': {'text': 'exact\n  尾部  '}},
                                      {'source': 3, 'read': {'text': 'second document'}}],
                    'relations': [{'source': 2, 'status': 'known', 'edges': [
                        {'kind': 'labelled_by', 'targets': [{'boundary_reference': 'missing'}]}]}],
                    'boundary_references': [{'id': 'missing', 'status': 'unresolved'}]}
        self.response = {'observation': self.doc, 'tui_view': {
            'version': VIEW_VERSION, 'complete_document': False,
            **{k: self.doc[k] for k in ('session', 'generation', 'observation_id', 'interaction_scope')},
            'text': 'public rows', 'reader': None, 'focused': None,
            'visible_bindings': [{'target': 2, 'label': 'derived', 'operations': self.doc['operations']}],
            'navigation_tools': {'actions': ['open_reader', 'find_action']}}}
        self.state = model_state('fixed goal', self.response, ['  literal\n'], [])

    def test_inline_feedback_remains_identical_when_structured_hides_scene_text(self):
        self.response['tui_view']['changes'] = {'open':False, 'count':2,
            'inline_text':'Changes 2/2\nSetting checked true -> false', 'execution_authority':False}
        state = model_state('fixed goal', self.response, ['  literal\n'], [])
        value = project(state, self.response, 'structured_navigation_v2')
        self.assertEqual(value['tui_view']['changes'], self.response['tui_view']['changes'])
        self.assertNotIn('text', value['tui_view'])

    def test_changes_view_keeps_the_common_rust_rendering(self):
        state = self.state
        state['tui_view']['changes'] = {'open': True, 'execution_authority': False}
        state['tui_view']['visible_bindings'] = []
        self.response['tui_view'] = copy.deepcopy(state['tui_view'])
        value = project(state, self.response, 'structured_navigation_v2')
        self.assertEqual(value['tui_view']['text'], state['tui_view']['text'])

    def test_domains_sources_and_common_evidence_are_exact_and_input_not_mutated(self):
        original = copy.deepcopy(self.response)
        for arm in ARMS:
            value = project(self.state, self.response, arm)
            result = audit(self.state, self.response, value, arm)
            self.assertTrue(result['execution_parameters_navigation_discovery_exact'])
            with self.assertRaises(ValueError):
                require_rq1(result)
        self.assertEqual(self.response, original)
        source = project(self.state, self.response, ARMS[1])['structured_source_paths']
        self.assertEqual(source['/nodes/1']['description'], 'public description')
        self.assertEqual(source['/text_payloads/0'], self.doc['text_payloads'][0])
        self.assertNotIn('/text_payloads/1', source)
        self.assertEqual(source['/boundary_references/0'], self.doc['boundary_references'][0])

    def test_scope_evidence_is_identical_in_both_navigation_interfaces(self):
        self.doc['nodes'][0].update(role='Window',states=['Other("active")'])
        self.doc['scopes']=[{'id':1,'root':1,'active':True}]
        state=model_state('Keep window open',self.response,[],[])
        done={'kind':'done','evidence':[{'kind':'node_state','target':1,
                                      'state':'Other("active")','present':True}]}
        validate_plan(done,self.response,[])
        for arm in ARMS[:2]:
            value=project(state,self.response,arm)
            audit(state,self.response,value,arm)
            self.assertEqual(value['current_scope_public_state'],state['current_scope_public_state'])
            self.assertEqual(value['done_evidence_scope'],state['done_evidence_scope'])
            self.assertEqual(value['tui_view']['visible_bindings'],state['tui_view']['visible_bindings'])

    def test_current_directory_page_is_common_to_both_navigation_arms(self):
        self.response['tui_view']['visible_bindings']=[]
        self.response['tui_view']['visible_public_sources']=[2]
        row={'index':0,'label':'Public group','group':True,'source':2,
             'selected':True,'execution_authority':False,'can_enter':True,'entry_ref':'nav-current-public-row'}
        self.response['tui_view']['palette']={'rows':[row],'mode':'public_source_directory',
                                           'path':['Menus'],'can_enter':True,'can_leave':True,
                                           'has_next_page':True,'has_previous_page':False}
        self.response['tui_view']['navigation_tools']['actions']+=['enter_group','leave_group','next_page']
        state=model_state('fixed goal',self.response,[],[])
        for arm in ARMS[:2]:
            value=project(state,self.response,arm);audit(state,self.response,value,arm)
            self.assertEqual(value['tui_view']['palette'],state['tui_view']['palette'])
            self.assertEqual(value['visible_public_state'],state['visible_public_state'])
            self.assertEqual(value['done_evidence_scope'],state['done_evidence_scope'])
            self.assertEqual(value['tui_view']['visible_bindings'],[])
        source=project(state,self.response,ARMS[1])['structured_source_paths']
        self.assertEqual(source['/nodes/1'],self.doc['nodes'][1])

    def test_protected_stale_mutated_and_broken_ancestor_rejected(self):
        value = project(self.state, self.response, ARMS[1])
        value['tui_view']['visible_bindings'][0]['operations'][0]['parameter_domain'] = {}
        with self.assertRaises(ValueError):
            audit(self.state, self.response, value, ARMS[1])
        for alteration in ('secret', 'cycle', 'missing'):
            response = copy.deepcopy(self.response)
            node = response['observation']['nodes'][1]
            if alteration == 'secret': node['text_input_kind'] = 'Password'
            if alteration == 'cycle': node['parent'] = 2
            if alteration == 'missing': node['parent'] = 999
            with self.assertRaises(ValueError):
                project(self.state, response, ARMS[1])

    def test_field_inventory_retains_null_empty_and_types(self):
        self.assertNotEqual(leaves({'x': None}), leaves({'x': ''}))
        self.assertNotEqual(leaves({'x': False}), leaves({'x': 0}))
        self.assertEqual(len(leaves({'x': [], 'y': {}})), 2)

    def test_readonly_rendered_sources_are_not_removed_from_the_structured_control(self):
        self.response['tui_view']['visible_public_sources']=[3]
        self.doc['nodes'][2]['text_fingerprint']={'status':'complete','algorithm':'sha256-utf8','sha256':'a'*64}
        state=model_state('goal',self.response,[],[])
        for arm in ARMS[:2]:
            value=project(state,self.response,arm);audit(state,self.response,value,arm)
            self.assertEqual(value['visible_public_state'],state['visible_public_state'])
            self.assertEqual(value['done_evidence_scope'],state['done_evidence_scope'])
        structured=project(state,self.response,ARMS[1])['structured_source_paths']
        self.assertEqual(structured['/nodes/2'],self.doc['nodes'][2])
        self.assertEqual(structured['/text_payloads/1'],self.doc['text_payloads'][1])


if __name__ == '__main__':
    unittest.main()
