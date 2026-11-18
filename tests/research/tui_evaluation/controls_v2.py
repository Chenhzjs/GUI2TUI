"""Explicit research interface controls; no GUI inference or execution.

Legacy representation.py is unchanged. These arms are RQ2 interfaces, NOT an
equal-information RQ1 ablation. All selected records come verbatim from Rust.
"""
import copy
import hashlib
import json

from jev_anything.tui import checked_view

VERSION = 'gui2tui.study-interfaces.v4-inline-changes'
ARMS = ('shared_tui_v2', 'structured_navigation_v2', 'full_document_v2')
COMMON_INSTRUCTION = '''Use the supplied public observation and advertised Rust navigation.
Only tui_view.visible_bindings supplies executable operations in EVERY condition.
Structured source records and full_public_document are public evidence, not
additional execution authority. Offscreen actions require the same navigation.
The structured interface has source paths, public descriptions and full Text for
selected sources; its Reader and Changes view retain the actual current rendered text.
If tui_view.text is absent, view_text evidence still refers to the actual Rust
view, never a serialization of structured records. All other plan, evidence,
batch, parameter, scope and readback rules apply identically.'''


def digest(value):
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, sort_keys=True,
                                    separators=(',', ':'), allow_nan=False).encode()).hexdigest()


def leaves(value, path=''):
    """JSON-pointer inventory, retaining types, nulls AND empty containers."""
    if isinstance(value, dict) and value:
        return {p: v for k, child in value.items()
                for p, v in leaves(child, path + '/' + k.replace('~', '~0').replace('/', '~1')).items()}
    if isinstance(value, list) and value:
        return {p: v for i, child in enumerate(value)
                for p, v in leaves(child, path + '/' + str(i)).items()}
    return {path: {'type': type(value).__name__, 'value': copy.deepcopy(value)}}


def source_projection(state, document):
    index = {n['id']: n for n in document['nodes']}
    if len(index) != len(document['nodes']):
        raise ValueError('Duplicate source identity')
    targets = {b['target'] for b in state['tui_view']['visible_bindings']}
    targets.update(state['tui_view'].get('visible_public_sources', []))
    targets.update(state['tui_view'].get('current_region_public_sources', []))
    targets.update(state['tui_view'].get('scope_surface_public_sources', []))
    focus = state['tui_view'].get('focused')
    if focus:
        targets.add(focus['target'])
    reader = state['tui_view'].get('reader')
    if reader:
        targets.add(reader['root'])
    targets.update(r['node']['id'] for r in state.get('recent_operation_readbacks', [])
                   if r.get('status') == 'observed')
    ancestors = set(targets)
    for target in targets:
        seen = set()
        current = target
        while current is not None:
            if current in seen or current not in index:
                raise ValueError('Missing or cyclic public ancestor')
            seen.add(current)
            ancestors.add(current)
            current = index[current].get('parent')
    selected = {}

    def take(key, predicate=lambda row: True):
        for i, row in enumerate(document.get(key, [])):
            if predicate(row):
                selected[f'/{key}/{i}'] = copy.deepcopy(row)

    take('nodes', lambda n: n['id'] in ancestors)
    take('relations', lambda r: r['source'] in ancestors)
    endpoint_ids = {t['node'] for r in document.get('relations', [])
                    if r['source'] in ancestors for e in r.get('edges', [])
                    for t in e['targets'] if 'node' in t and not t.get('boundary')}
    take('nodes', lambda n: n['id'] in endpoint_ids)
    # Outside-scope/unresolved/redacted endpoints remain boundary records.
    # Never dereference them or use them as new seeds for capability discovery.
    take('boundary_references')
    take('scopes')
    for key in ('text_payloads', 'document_probes', 'value_domains', 'table_position_reads'):
        take(key, lambda row: row['source'] in targets)
    take('choices', lambda row: row['owner'] in targets)
    take('tables', lambda row: row['owner'] in targets)
    take('virtual_collections', lambda row: row['owner'] in targets)
    take('sources', lambda row: row['source'] in targets)
    # Complete Rust content records for selected roots; all referenced payloads
    # must travel too. This is explicitly stronger than the Human Reader page.
    take('content', lambda row: row['root'] in targets)
    payload_sources = {b['text']['payload_ref']['text_source']
                       for path, row in selected.items() if path.startswith('/content/')
                       for b in row['blocks'] if 'payload_ref' in b['text']}
    take('text_payloads', lambda row: row['source'] in payload_sources)
    for key in ('completeness', 'readable_scope', 'interaction_scope', 'structures_version'):
        if key in document:
            selected['/' + key] = copy.deepcopy(document[key])
    # The existing parent/children paths ARE the hierarchy. No Python grouping,
    # inferred aliases, effect predictions, pruning by task or token cropping.
    return selected


def project(state, response, arm):
    if arm not in ARMS:
        raise ValueError('Unknown versioned interface')
    document, view, _ = checked_view(response)
    if state['tui_view'] != view:
        raise ValueError('State is not the current Rust view')
    if any(n.get('redacted') or n.get('text_input_kind') == 'Password'
           for n in document['nodes']):
        raise ValueError('Protected source in producer document')
    value = copy.deepcopy(state)
    if arm == 'shared_tui_v2':
        return value
    if not view.get('reader') and not (view.get('changes') or {}).get('open'):
        value['tui_view'].pop('text')
    if arm == 'full_document_v2':
        value['full_public_document'] = copy.deepcopy(document)
    else:
        value['structured_source_paths'] = source_projection(state, document)
    return value


def audit(state, response, transformed, arm):
    """Audit the actual material to be encoded; never assert RQ1 equivalence."""
    expected = project(state, response, arm)
    if leaves(expected) != leaves(transformed):
        raise ValueError('Interface payload changed after source projection')
    for key in state:
        if key != 'tui_view' and transformed.get(key) != state[key]:
            raise ValueError('Common evidence/task/history changed')
    before, after = state['tui_view'], transformed['tui_view']
    if {k: v for k, v in before.items() if k != 'text'} != {k: v for k, v in after.items() if k != 'text'}:
        raise ValueError('Navigation, discovery or execution/parameter inventory changed')
    source_facts = {}
    for path, value in transformed.get('structured_source_paths', {}).items():
        original = response['observation']
        for part in path.strip('/').split('/'):
            original = original[int(part)] if isinstance(original, list) else original[part]
        if leaves(original) != leaves(value):
            raise ValueError('Unrecoverable Rust source field')
        source_facts.update(leaves(value, path))
    return {'version': VERSION, 'arm': arm, 'state_sha256': digest(transformed),
            'source_fact_inventory': source_facts,
            'shared_fields_exact': True, 'execution_parameters_navigation_discovery_exact': True,
            'task_history_readbacks_exact': True,
            'actual_tui_text_retained': 'text' in after,
            'rq1_equal_information_established': False,
            'rq1_blocker': 'Rendered TUI text has no complete field/span provenance; '
                           'structured sources may expose additional values/full Text. RQ2 only.'}


def require_rq1(audit_result):
    if not audit_result['rq1_equal_information_established']:
        raise ValueError(audit_result['rq1_blocker'])
