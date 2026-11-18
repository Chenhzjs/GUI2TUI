"""Summarize separate frozen cohorts from actual HTTP usage, never pooled rates."""
import argparse
import collections
import hashlib
import json
from pathlib import Path
import statistics


def summary(ledger, family):
    rows = [row for row in ledger['runs'] if row.get('family') == family]
    result = {}
    for arm in sorted({row['arm'] for row in rows}):
        runs = [row for row in rows if row['arm'] == arm]
        paid = [row for row in runs if row['provider_calls'] > 0]
        result[arm] = {'scheduled_or_recorded_slots': len(runs), 'HTTP_attempted_runs': len(paid),
                       'independent_goal_true': sum(r.get('independent_task_completion') is True for r in runs),
                       'independent_goal_false': sum(r.get('independent_task_completion') is False for r in runs),
                       'independent_goal_unknown': sum(r.get('independent_task_completion') is None for r in runs),
                       'HTTP_zero_runs': sum(r['provider_calls'] == 0 for r in runs),
                       'model_done': sum(r.get('model_done') is True for r in runs),
                       'done_but_independent_false': sum(r.get('model_done') is True and
                           r.get('independent_task_completion') is False for r in runs),
                       'all_attempt_input_tokens': sum(r.get('input_tokens', 0) for r in runs),
                       'provider_calls': sum(r['provider_calls'] for r in runs),
                       'statuses': dict(collections.Counter(r['status'] for r in runs))}
    return result


def audit(root):
    ledger = json.loads((root / 'usage-ledger.json').read_text())
    freeze = json.loads((root / 'model-freeze.json').read_text())
    actual = reported = hit = miss = 0
    requests = []
    unknown_usage = []
    for case in sorted((root / 'runs').iterdir()):
        prior = None
        prefix_checks = 0
        for path in sorted((case / 'http').glob('*-request.json'), key=lambda p: int(p.name.split('-')[0])):
            index = path.name.split('-')[0]
            meta_path = path.with_name(index + '-metadata.json')
            if not meta_path.exists():
                unknown_usage.append(str(path))
                continue
            meta = json.loads(meta_path.read_text())
            data = json.loads(path.read_text())
            response_path = path.with_name(index + '-response.json')
            response = json.loads(response_path.read_text()) if response_path.exists() else {}
            usage = response.get('usage') or {}
            actual += meta['charged_input_tokens']
            reported += usage.get('prompt_tokens') or 0
            hit += usage.get('prompt_cache_hit_tokens') or 0
            miss += usage.get('prompt_cache_miss_tokens') or 0
            if meta['arm'] != 'snapshot' and prior is not None:
                prior_data, prior_reply = prior
                count = len(prior_data['messages'])
                assert data['messages'][:count] == prior_data['messages']
                assert data['messages'][count] == {'role': 'assistant', 'content': prior_reply}
                prefix_checks += 1
            content = (response.get('choices') or [{}])[0].get('message', {}).get('content')
            prior = (data, content)
            requests.append({'file': str(path.relative_to(root)),
                             'sha256': hashlib.sha256(path.read_bytes()).hexdigest(),
                             'response_model': response.get('model'),
                             'charged_input_tokens': meta['charged_input_tokens'],
                             'status': meta['http_status']})
    assert actual == ledger['charged_input_tokens']
    assert reported == ledger['actual_reported_input_tokens']
    assert len(requests) == ledger['provider_attempts']
    assert hit == ledger['cache_hit_tokens'] and miss == ledger['cache_miss_tokens']
    indexed = {(r['task'], r['repeat'], r['arm']): r for r in ledger['runs']
               if r.get('family') == 'primary'}
    pairs = []
    for task, repetition in sorted({(r['task'], r['repeat']) for r in ledger['runs']
                                    if r.get('family') == 'primary'}):
        a = indexed.get((task, repetition, 'shared_tui'))
        b = indexed.get((task, repetition, 'structured'))
        if a is None or b is None:
            continue
        paid = a['provider_calls'] > 0 and b['provider_calls'] > 0
        pairs.append({'task': task, 'repeat': repetition, 'both_HTTP_attempted': paid,
                      'shared_tui_goal': a.get('independent_task_completion'),
                      'structured_goal': b.get('independent_task_completion'),
                      'shared_tui_status': a['status'], 'structured_status': b['status'],
                      'shared_tui_input': a.get('input_tokens', 0),
                      'structured_input': b.get('input_tokens', 0)})
    eligible = [p for p in pairs if p['both_HTTP_attempted']]
    a_cost = sum(p['shared_tui_input'] for p in eligible)
    b_cost = sum(p['structured_input'] for p in eligible)
    return {'cohort': str(root), 'recorded_run_slots': len(ledger['runs']),
            'frozen_planned_slots': len(freeze['schedule']),
            'HTTP_attempts': len(requests), 'charged_input_tokens': actual,
            'provider_reported_input_tokens': reported, 'cache_hit_tokens': hit,
            'cache_miss_tokens': miss, 'output_tokens': ledger['output_tokens'],
            'HTTP_statuses': dict(collections.Counter(r['status'] for r in requests)),
            'response_models': sorted({r['response_model'] for r in requests}),
            'unknown_usage_request_files': unknown_usage,
            'families': {family: summary(ledger, family) for family in
                         ('primary', 'ablation', 'full-cost-diagnostic')},
            'paired_runs': pairs,
            'both_HTTP_attempted_pairs_only': {'n': len(eligible), 'shared_tui_input': a_cost,
                'structured_input': b_cost,
                'observed_input_reduction': 1 - a_cost / b_cost if b_cost else None,
                'shared_tui_goal_true': sum(p['shared_tui_goal'] is True for p in eligible),
                'structured_goal_true': sum(p['structured_goal'] is True for p in eligible),
                'missing_pairs_are_budget_or_incomplete_not_random': True,
                'interpretation': 'descriptive pilot only; correlated repetitions and budget censoring'},
            'actual_requests': requests}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--output', type=Path, help='New output file; existing reports are never overwritten')
    args = parser.parse_args()
    roots = [args.evidence, args.evidence / 'repair/study-v2']
    cohorts = [audit(root) for root in roots]
    report = {'cohorts_not_pooled': cohorts,
              'combined_input_tokens': sum(c['charged_input_tokens'] for c in cohorts),
              'combined_provider_calls': sum(c['HTTP_attempts'] for c in cohorts),
              'authorized_input_cap': 1000000,
              'remaining': 1000000 - sum(c['charged_input_tokens'] for c in cohorts),
              'no_stability_or_generalization_conclusion': True}
    assert report['remaining'] >= 0
    with (args.output or args.evidence / 'analysis.json').open('x') as output:
        json.dump(report, output, ensure_ascii=False, indent=2)
    print(json.dumps({key: value for key, value in report.items() if key != 'cohorts_not_pooled'}, indent=2))
    for cohort in cohorts:
        print(json.dumps({key: cohort[key] for key in
              ('cohort', 'families', 'both_HTTP_attempted_pairs_only')}, ensure_ascii=False, indent=2))
