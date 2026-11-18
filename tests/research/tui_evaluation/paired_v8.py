"""Explicit reader-v7 / Rust-feedback post-fix recheck of all prior independent failures/unknowns.

Reuses the current paired controller; never pools old/new model conditions.
All goals, authorities, execution budgets and cumulative budget caps stay fixed.
"""
import argparse
import copy
import json
from pathlib import Path
import subprocess
import sys
import time

import paired_v5 as base
from retry_policy_v6 import RetryLedger
from visual_review_v1 import make_case, save_new


def select_issues(rows):
    keys = [(r['task'], r['arm']) for r in rows]
    if len(keys) != len(set(keys)):
        raise ValueError('Duplicate prior condition')
    return [copy.deepcopy(r) for r in rows
            if r['arm'] in ('shared_tui_v2', 'structured_navigation_v2')
            and r['independent_completion_with_GUI'] is not True]


def main():
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument('--evidence', type=Path, required=True)
    args, _ = parser.parse_known_args()
    root = args.evidence.resolve()
    sys.path[:0] = [str(root), str(root/'src'), str(root/'client-src')]
    plan = json.loads((root/'continuation-plan.json').read_text())
    for key, hash_key in [('prior_corrected_rows','prior_corrected_rows_sha256'),
                          ('prior_model_summary','prior_model_summary_sha256')]:
        if base.digest_file(plan[key]) != plan[hash_key]:
            raise ValueError('Prior immutable outcomes/accounting changed')
    issues = select_issues(json.loads(Path(plan['prior_corrected_rows']).read_text()))
    slots = plan['selected_slots']
    if [(r['task'],r['arm']) for r in issues] != [(r['task'],r['arm']) for r in slots]:
        raise ValueError('Frozen all-failure/unknown selector changed')
    prior = json.loads(Path(plan['prior_model_summary']).read_text())['ledger']
    protocol = json.loads((root/'protocol-proposal.json').read_text())
    frozen = json.loads((root/'freeze.json').read_text())
    from harness import C

    def capture(task, case, stage, ax):
        started = time.monotonic()
        metadata = {'stage':stage,'evaluator_only':True,'sent_to_Agent':False,
                    'source':'public Gdk isolated Xvfb root capture','case_PID':ax.get('pid')}
        if (not ax.get('application_registered') or ax.get('errors') or any(
            n.get('redacted') or 'password' in n.get('role','').lower() for n in ax.get('rows',[]))):
            metadata.update(status='not_captured',reason='AX acquisition or protected-content boundary')
        else:
            remote = frozen['remote_root']+'/'+str(case.relative_to(root))
            path = case/(stage+'-GUI.png')
            result = subprocess.run(['docker','exec','--user','501',C,'sh','-c',
                '. "$1/session.env"; exec /usr/bin/python3 "$2" "$3"', 'evaluator-capture',
                remote,frozen['remote_root']+'/harness/capture_gui.py',remote+'/'+path.name],
                capture_output=True,text=True,timeout=30)
            if result.returncode:
                metadata.update(status='not_captured',reason=result.stderr)
            else:
                metadata.update(status='captured',image=str(path),sha256=base.digest_file(path))
        metadata['wall_seconds']=time.monotonic()-started
        base.save(case/(stage+'-capture.json'),metadata)

    original_schedule, original_ledger = base.schedule, base.Ledger
    try:
        def selected(tasks, arms):
            original = original_schedule(tasks, plan['original_schedule_arms'])
            for slot in slots:
                ref = original[slot['origin_slot_index']]
                if any(ref[k] != slot[k] for k in ('task','arm','repeat')):
                    raise ValueError('Original task/schedule identity changed')
            return copy.deepcopy(slots)
        base.schedule=selected
        base.Ledger=lambda limits: RetryLedger(limits,prior=prior,manual_resume=True,
            expected_model=protocol['proposal_model'],per_trial_input_limit=protocol['conservative_trial_input_cap'])
        base.main(provider_retries=2,inspect_settings=False,capture_callback=capture,
                  study_suffix='v8',record_events=True,preflight_tasks=protocol['preflight_subset'])
    finally:
        base.schedule,base.Ledger=original_schedule,original_ledger
    mode='model' if '--run' in sys.argv else 'preflight'
    summary=json.loads((root/mode/'summary.json').read_text())
    tasks={t['id']:t for t in json.loads((root/'tasks-freeze.json').read_text())['tasks']}
    pending=[]
    for i,row in enumerate(summary['rows']):
        if row['independent_task_completion'] is not None or row['provider_HTTP_calls']==0:
            continue
        case=root/mode/'runs'/('c%03d'%i)
        before,after=case/'before-GUI.png',case/'after-GUI.png'
        if before.exists() and after.exists() and row.get('oracle_after'):
            review=make_case(tasks[row['task']],row['oracle_after'],before,after,
                             owner_verified=True,isolated_public_fixture=True)
            save_new(case/'visual-review-pending.json',review)
            pending.append({'case':str(case),'status':'pending_actual_original_PNG_review'})
    base.save(root/mode/'visual-review-roster.json',pending)


if __name__=='__main__':
    main()
