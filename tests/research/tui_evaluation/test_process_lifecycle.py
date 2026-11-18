import subprocess
import unittest
from unittest.mock import Mock
from process_lifecycle import finish_process


class LifecycleTests(unittest.TestCase):
    def test_finished_child_is_not_signalled(self):
        child = Mock(pid=1)
        child.wait.return_value = 0
        result = finish_process(child)
        child.terminate.assert_not_called()
        child.kill.assert_not_called()
        self.assertEqual(result['returncode'], 0)
        self.assertIsNone(result['remote_completion'])

    def test_hung_transport_reaped_without_claiming_remote_result(self):
        child = Mock(pid=2)
        child.wait.side_effect = [subprocess.TimeoutExpired('docker', 20),
                                 subprocess.TimeoutExpired('docker', 5), -9]
        result = finish_process(child)
        child.terminate.assert_called_once()
        child.kill.assert_called_once()
        self.assertEqual(child.wait.call_count, 3)
        self.assertIsNone(result['remote_completion'])
