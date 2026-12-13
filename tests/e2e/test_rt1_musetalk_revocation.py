"""Resource revocation must route through canonical worker shutdown."""
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from rt1_media_worker_server import stop_on_resource_revocation


class ResourceRevocationTest(unittest.TestCase):
    def test_revoked_candidate_fences_before_server_shutdown(self):
        with tempfile.TemporaryDirectory() as temp:
            marker = Path(temp) / "revoked"
            marker.touch()
            calls = Mock()
            stop_on_resource_revocation(
                SimpleNamespace(_candidate_revocation=marker),
                calls.lifecycle, calls.server, threading.Event(),
            )
            self.assertEqual(
                [str(call) for call in calls.mock_calls],
                ["call.lifecycle.request_shutdown()", "call.server.shutdown()"],
            )

    def test_legacy_renderer_has_no_revocation_watcher(self):
        calls = Mock()
        stop_on_resource_revocation(None, calls.lifecycle, calls.server, threading.Event())
        self.assertEqual(calls.mock_calls, [])


if __name__ == "__main__":
    unittest.main()
