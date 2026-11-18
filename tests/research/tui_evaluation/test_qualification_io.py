import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from qualification_io import publish_json


class ReadyPublicationTests(unittest.TestCase):
    def test_ready_is_invisible_until_complete_and_never_overwritten(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'ready.json'
            original_dump = json.dump

            def slow_dump(value, stream, **kwargs):
                self.assertFalse(path.exists())
                stream.write('{')
                stream.flush()
                self.assertFalse(path.exists())
                stream.seek(0)
                original_dump(value, stream, **kwargs)

            with patch('qualification_io.json.dump', side_effect=slow_dump):
                publish_json(path, {'pid': 12, 'app_name': 'public'})
            self.assertEqual(json.loads(path.read_text()), {'pid': 12, 'app_name': 'public'})
            with self.assertRaises(FileExistsError):
                publish_json(path, {'pid': 99})
            self.assertEqual(json.loads(path.read_text())['pid'], 12)
