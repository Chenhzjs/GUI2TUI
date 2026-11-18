"""Explicit v6 continuation/diagnostics with carried caps, bounded retry and GUI review.

No Full document dispatch. No old/new source-condition score pooling. Before/after
screenshots belong only to the evaluator and never enter model observations.
"""
import argparse
import copy
import json
from pathlib import Path
import subprocess
import time

import paired_v5 as base
from retry_policy_v6 import RetryLedger
from visual_review_v1 import make_case, save_new


def main():
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument('--evidence', type=Path, required=True)
    args, _ = parser.parse_known_args()
    root = args.evidence.resolve()
    __import__('sys').path[:0] = [str(root), str(root / 'src'), str(root / 'client-src')]
    plan = json.loads((root / 'continuation-plan.json').read_text())
    prior_path = Path(plan['prior_combined_summary'])
    if base.digest_file(prior_path) != plan['prior_summary_sha256']:
        raise ValueError('Prior outcomes/accounting changed')
    prior = json.loads(prior_path.read_text())
    index = {(r['task'], r['arm']): r for r in prior['rows']}
    slots = plan['selected_slots']
    keys = [(r['task'], r['arm']) for r in slots]
    if len(keys) != len(set(keys)):
        raise ValueError('Repeated condition in new cohort')
    for slot in slots:
        old = index[(slot['task'], slot['arm'])]
        if slot['arm'] not in ('shared_tui_v2', 'structured_navigation_v2'):
            raise ValueError('Full document is deferred')
        if slot['cohort'] == 'previously_unrun':
            if old['provider_HTTP_calls'] or old['status'] != 'not_attempted_batch_stop':
                raise ValueError('Previously-unrun condition was already attempted')
        elif slot['cohort'] == 'diagnostic_recheck':
            if not old['provider_HTTP_calls'] or old['status'] == 'model_completed' and old['independent_task_completion'] is True:
                raise ValueError('Diagnostic selector differs from the frozen all-issue set')
        else:
            raise ValueError('Unknown cohort')
    protocol = json.loads((root / 'protocol-proposal.json').read_text())
    frozen = json.loads((root / 'freeze.json').read_text())
    from harness import C

    def capture(task, case, stage, ax):
        tick = time.monotonic()
        metadata = {'stage': stage, 'evaluator_only': True, 'sent_to_Agent': False,
                    'source': 'public Gdk isolated Xvfb root capture', 'case_PID': ax.get('pid')}
        if (not ax.get('application_registered') or ax.get('errors') or any(
            n.get('redacted') or 'password' in n.get('role', '').lower() for n in ax.get('rows', []))):
            metadata.update(status='not_captured', reason='AX acquisition or protected-content boundary')
        else:
            remote = frozen['remote_root'] + '/' + str(case.relative_to(root))
            image = stage + '-GUI.png'
            result = subprocess.run(['docker', 'exec', '--user', '501', C, 'sh', '-c',
                '. "$1/session.env"; exec /usr/bin/python3 "$2" "$3"', 'evaluator-capture',
                remote, frozen['remote_root'] + '/harness/capture_gui.py', remote + '/' + image],
                capture_output=True, text=True, timeout=30)
            if result.returncode:
                metadata.update(status='not_captured', reason=result.stderr)
            else:
                metadata.update(status='captured', image=str(case / image), sha256=base.digest_file(case / image))
        metadata['wall_seconds'] = time.monotonic() - tick
        base.save(case / (stage + '-capture.json'), metadata)

    original_schedule, original_ledger = base.schedule, base.Ledger
    try:
        def selected(tasks, arms):
            original = original_schedule(tasks, arms)
            for slot in slots:
                reference = original[slot['origin_slot_index']]
                if any(reference[k] != slot[k] for k in ('task', 'arm', 'repeat')):
                    raise ValueError('Frozen original schedule identity changed')
            return copy.deepcopy(slots)
        base.schedule = selected
        base.Ledger = lambda limits: RetryLedger(limits, prior=prior['ledger'], manual_resume=True,
            expected_model=protocol['proposal_model'], per_trial_input_limit=protocol['conservative_trial_input_cap'])
        base.main(provider_retries=2, inspect_settings=False, capture_callback=capture, study_suffix='v6')
    finally:
        base.schedule, base.Ledger = original_schedule, original_ledger
    mode = 'model' if '--run' in __import__('sys').argv else 'preflight'
    summary = json.loads((root / mode / 'summary.json').read_text())
    tasks = {t['id']: t for t in json.loads((root / 'tasks-freeze.json').read_text())['tasks']}
    pending = []
    for i, row in enumerate(summary['rows']):
        if row['independent_task_completion'] is not None or row['provider_HTTP_calls'] == 0:
            continue
        case = root / mode / 'runs' / ('c%03d' % i)
        before, after = case / 'before-GUI.png', case / 'after-GUI.png'
        if before.exists() and after.exists() and row.get('oracle_after'):
            try:
                review = make_case(tasks[row['task']], row['oracle_after'], before, after,
                                   owner_verified=True, isolated_public_fixture=True)
            except ValueError as error:
                pending.append({'case':str(case),'status':'unknown','reason':str(error)})
            else:
                save_new(case / 'visual-review-pending.json', review)
                pending.append({'case':str(case),'status':'pending_actual_visual_review'})
    base.save(root / mode / 'visual-review-roster.json', pending)


if __name__ == '__main__':
    main()
