import tempfile
import unittest
from gui_session_lock import exclusive_gui_environment


class GuiSessionLockTests(unittest.TestCase):
    def test_same_environment_cannot_launch_twice_and_releases_on_error(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(ValueError, 'exit test'):
                with exclusive_gui_environment('shared-container', lock_directory=directory):
                    with self.assertRaisesRegex(RuntimeError, 'already in use'):
                        with exclusive_gui_environment('shared-container', lock_directory=directory):
                            self.fail('second launch must not run')
                    raise ValueError('exit test')
            with exclusive_gui_environment('shared-container', lock_directory=directory):
                pass

    def test_distinct_containers_do_not_share_an_ipc_namespace(self):
        with tempfile.TemporaryDirectory() as directory:
            with exclusive_gui_environment('one', lock_directory=directory):
                with exclusive_gui_environment('two', lock_directory=directory):
                    pass
