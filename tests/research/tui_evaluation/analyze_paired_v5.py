"""Analyze one actual model cohort; reject stubs and retain unknown/unsent slots."""
import argparse
import collections
import json
from pathlib import Path
import random


def analyze(summary, protocol, tasks):
    if summary.get('mode') != 'model' or summary.get('not_model_results') is not False:
        raise ValueError('Preflight/stub data cannot be analyzed as model effects')
    if summary['ledger'].get('stop') in ('provider_response_model_changed', 'provider_model_identity_unknown'):
        raise ValueError('Provider model identity is not one frozen condition; review raw ledger, do not pool scores')
    rows, calls = summary['rows'], summary['ledger']['calls']
    if len(calls) != sum(r['provider_HTTP_calls'] for r in rows):
        raise ValueError('Actual HTTP attempts and cost ledger disagree; do not report effects/cost')
    if len(rows) != len(summary['schedule_all_24_tasks']):
        raise ValueError('Incomplete slot roster; keep all scheduled/not-attempted reasons')
    index = {(r['task'], r['arm']): r for r in rows}
    app = {t['id']: t['application'] for t in tasks}
    by_arm = {}
    for arm in protocol['arms']:
        group = [r for r in rows if r['arm'] == arm]
        usage = [c for c in calls if c['arm'] == arm]
        true = sum(r['provider_HTTP_calls'] > 0 and r['independent_task_completion'] is True for r in group)
        cost = sum(c['charged_input'] * .3e-6 + c['charged_output'] * 1.2e-6 for c in usage)
        by_arm[arm] = {'frozen_tasks': len(group), 'HTTP_attempted_trials': sum(r['provider_HTTP_calls'] > 0 for r in group),
                       'HTTP_attempted_goal_true': true,
                       'recorded_end_state_true_including_no_HTTP': sum(r['independent_task_completion'] is True for r in group),
                       'recorded_goal_false': sum(r['independent_task_completion'] is False for r in group),
                       'recorded_goal_unknown': sum(r['independent_task_completion'] is None for r in group),
                       'startup_already_true': sum(r.get('oracle_before', {}).get('complete') is True for r in group),
                       'startup_unknown': sum(r.get('oracle_before', {}).get('complete') is None for r in group),
                       'model_done': sum(r.get('model_done') is True for r in group),
                       'statuses': dict(collections.Counter(r['status'] for r in group)),
                       'evaluator_GUI_actions': sum(r['evaluator_GUI_actions'] for r in group),
                       'all_call_input': sum(c['charged_input'] for c in usage),
                       'all_call_output': sum(c['charged_output'] for c in usage),
                       'unknown_provider_usage': sum(not c['usage_known'] for c in usage),
                       'conservative_USD_envelope': cost,
                       'envelope_per_independently_complete_task': cost / true if true else None,
                       'real_cache_usage': [c['usage'] for c in usage], 'not_an_actual_bill': True}
    pairs, known = [], []
    bounds = []
    for task in tasks:
        a, b = (index[(task['id'], arm)] for arm in protocol['arms'][:2])
        x = a['independent_task_completion'] if a['provider_HTTP_calls'] > 0 else None
        y = b['independent_task_completion'] if b['provider_HTTP_calls'] > 0 else None
        minimum = (int(x) if x is not None else 0) - (int(y) if y is not None else 1)
        maximum = (int(x) if x is not None else 1) - (int(y) if y is not None else 0)
        bounds.append((minimum, maximum))
        delta = int(x) - int(y) if x is not None and y is not None else None
        pair = {'task': task['id'], 'application': app[task['id']], 'eligible_pre_model': task['id'] in protocol['eligible'],
                'tui_goal': x, 'structured_goal': y, 'paired_difference': delta,
                'both_HTTP_attempted': a['provider_HTTP_calls'] > 0 and b['provider_HTTP_calls'] > 0}
        pairs.append(pair)
        if pair['eligible_pre_model'] and pair['both_HTTP_attempted'] and delta is not None:
            known.append(pair)
    clusters = collections.defaultdict(list)
    for pair in known:
        clusters[pair['application']].append(pair['paired_difference'])
    ci = None
    if len(clusters) >= 2:
        rng, estimates = random.Random(20261031), []
        names = sorted(clusters)
        for _ in range(2000):
            selected = [v for name in rng.choices(names, k=len(names)) for v in clusters[name]]
            estimates.append(sum(selected) / len(selected))
        estimates.sort()
        ci = [estimates[49], estimates[1949]]
    return {'arms': by_arm, 'pairs_all_tasks': pairs,
            'full_roster_unknown_completion_difference_bounds': [sum(x[0] for x in bounds) / len(bounds),
                                                               sum(x[1] for x in bounds) / len(bounds)],
            'known_both_HTTP_eligible_pairs_only': {'n': len(known), 'applications': len(clusters),
                'mean_difference': sum(p['paired_difference'] for p in known) / len(known) if known else None,
                'exploratory_application_cluster_bootstrap_95pct': ci,
                'conditional_subset_not_full_roster_effect': True, 'budget_censoring_is_not_random': True},
            'small_development_exposed_cohort_no_equivalence_or_generalization_claim': True,
            'batch_stop': summary['ledger']['stop'], 'single_frozen_cohort_only': True}


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--evidence', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    args = p.parse_args()
    result = analyze(json.loads((args.evidence / 'model/summary.json').read_text()),
                     json.loads((args.evidence / 'protocol-proposal.json').read_text()),
                     json.loads((args.evidence / 'tasks-freeze.json').read_text())['tasks'])
    with args.output.open('x') as stream:
        json.dump(result, stream, ensure_ascii=False, indent=2)
