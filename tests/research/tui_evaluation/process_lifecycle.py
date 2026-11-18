"""Bounded research-process cleanup; never retries GUI operations."""
import subprocess


def finish_process(process, *, timeout=20, kill_timeout=5):
    """Reap the local child even when its remote service cannot respond.

    Killing a local transport does not establish the fate of a remote write.
    Callers must retain their stop marker and unknown-delivery evidence.
    """
    result = {'local_pid': process.pid, 'termination_requested': False,
              'kill_requested': False, 'remote_completion': None}
    try:
        result['returncode'] = process.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        result['termination_requested'] = True
        process.terminate()
        try:
            result['returncode'] = process.wait(timeout=kill_timeout)
        except subprocess.TimeoutExpired:
            result['kill_requested'] = True
            process.kill()
            result['returncode'] = process.wait(timeout=kill_timeout)
    return result
