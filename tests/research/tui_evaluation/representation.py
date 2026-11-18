"""Research-only observation controls. Execution always uses the unmodified runner.

These controls change information presentation, never the live G2T response,
visible operation set, navigation implementation, or operation authority.
"""
import copy

ARMS = ('shared_tui', 'structured', 'full_evidence', 'no_aux', 'snapshot')


def retain_source_paths(value, targets):
    """Mechanical pruning of an existing Rust tree, retaining ancestor records."""
    if isinstance(value, list):
        return [kept for item in value
                if (kept := retain_source_paths(item, targets)) is not None]
    if not isinstance(value, dict):
        return None
    result = copy.deepcopy(value)
    own = bool(set(value.get('source_nodes', [])) & targets) or value.get('source') in targets
    descendant = False
    for key in ('children', 'group'):
        if key in value:
            child = retain_source_paths(value[key], targets)
            result[key] = child if child is not None else ([] if key == 'children' else {})
            descendant |= bool(child)
    return result if own or descendant else None


def project(state, document, arm):
    if arm not in ARMS:
        raise ValueError('Unknown frozen research arm')
    value = copy.deepcopy(state)
    if arm in ('shared_tui', 'snapshot'):
        return value
    if arm == 'no_aux':
        value.pop('visible_public_state')
        value.pop('recent_operation_readbacks')
        return value
    view = value['tui_view']
    # The real Rust response is retained separately and validates all plans.
    # A Reader's actual text is common content, not an invented text summary.
    if not view.get('reader'):
        view.pop('text')
    if arm == 'full_evidence':
        value['full_public_document'] = copy.deepcopy(document)
    else:
        targets = {b['target'] for b in view['visible_bindings']}
        for item in value.get('recent_operation_readbacks', []):
            if item.get('status') == 'observed':
                targets.add(item['node']['id'])
        index = {n['id']: n for n in document['nodes']}
        for target in list(targets):
            parent = index[target].get('parent')
            while parent is not None and parent not in targets:
                targets.add(parent)
                parent = index[parent].get('parent')
        # Serialize existing Rust products verbatim; no inferred fields/groups.
        value['structured_presentation'] = {
            key: retain_source_paths(document[key], targets)
            for key in ('regions', 'commands', 'choices')
        }
        value['structured_presentation']['scopes'] = copy.deepcopy(document['scopes'])
        # Give this strong structured control all available Rust content and
        # payloads, including offscreen material. This asymmetry is explicit:
        # results concern the joint observation interface, not equal information.
        for key in ('content', 'text_payloads'):
            value['structured_presentation'][key] = copy.deepcopy(document.get(key, []))
        value['structured_presentation']['target_sources_and_ancestors'] = [
            copy.deepcopy(n) for n in document['nodes'] if n['id'] in targets]
        relation_records = [
            copy.deepcopy(rel) for rel in document['relations']
            if rel['source'] in targets]
        value['structured_presentation']['public_relation_records'] = relation_records
        endpoint_ids = {endpoint['node'] for rel in relation_records
                        for edge in rel.get('edges', [])
                        for endpoint in edge['targets'] if 'node' in endpoint}
        value['structured_presentation']['relation_endpoint_sources'] = [
            copy.deepcopy(n) for n in document['nodes'] if n['id'] in endpoint_ids]
        # Relation endpoints remain in the same response, including unresolved
        # and outside-scope statuses. Do not guess their semantic meaning.
        value['structured_presentation']['relation_endpoint_inventory'] = copy.deepcopy(
            document['boundary_references'])
    return value


def execution_inventory(state):
    return [operation for binding in state['tui_view']['visible_bindings']
            for operation in binding['operations']]
