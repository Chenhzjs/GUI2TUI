import contextlib
import io
import json
import os
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch


class OracleTests(unittest.TestCase):
    def test_failed_public_read_cannot_prove_the_other_document_was_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            task = {'id': 'close-control', 'oracle': 'close_b',
                    'assets': {'report-a.txt': 'keep A', 'report-b.txt': 'close B'}}
            (root / 'task.json').write_text(json.dumps(task))
            snapshot = {'application_registered': True, 'errors': ['unavailable endpoint'],
                        'rows': [{'role': 'text', 'editable': True, 'text': 'keep A'},
                                 {'role': 'frame', 'showing': True, 'label': 'report-a.txt'}]}
            for stem, errors, expected in [('partial', ['unavailable endpoint'], None),
                                           ('known', [], True)]:
                snapshot['errors'] = errors
                (root / (stem + '-AX.json')).write_text(json.dumps(snapshot))
                with patch.dict(os.environ, CASE_ROOT=directory, ORACLE_STEM=stem):
                    with contextlib.redirect_stdout(io.StringIO()):
                        runpy.run_path(str(Path(__file__).with_name('oracle.py')))
                result = json.loads((root / (stem + '-oracle.json')).read_text())
                self.assertIs(result['complete'], expected)
