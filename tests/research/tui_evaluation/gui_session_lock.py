"""Serialize research GUI sessions sharing one canonical container identity.

A fresh DISPLAY/HOME does not isolate application singleton IPC. All current
research launchers must hold this lock for the entire session, including cleanup.
"""
from contextlib import contextmanager
import fcntl
import hashlib
from pathlib import Path
import tempfile


@contextmanager
def exclusive_gui_environment(container, *, lock_directory=None):
    if not isinstance(container, str) or not container:
        raise ValueError('A canonical research container identity is required')
    directory = Path(lock_directory) if lock_directory else Path(tempfile.gettempdir()) / 'gui2tui-research-session-locks'
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    path = directory / (hashlib.sha256(container.encode()).hexdigest() + '.lock')
    with path.open('a+') as stream:
        try:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise RuntimeError('Research GUI environment already in use; refuse concurrent application launch') from None
        try:
            yield
        finally:
            fcntl.flock(stream, fcntl.LOCK_UN)
