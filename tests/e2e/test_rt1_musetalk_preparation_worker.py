"""Provider receipt tests without CUDA or biometric fixtures."""
import hashlib
import fcntl
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from rt1_musetalk_preparation_worker import Worker, atomic_json


class PreparationWorkerTests(unittest.TestCase):
    def test_inherited_pending_never_restarts_or_claims_cancel(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            directory = root / "jobs"
            directory.mkdir(mode=0o700)
            worker = Worker(directory, "a" * 32, "b" * 64, root,
                            "c" * 40, "d" * 64, "e" * 64)
            binding = dict(owner_id="a" * 32, persona_id="person", persona_version=1,
                           job_id="f" * 32, reference_sha256=hashlib.sha256(b"x").hexdigest(),
                           configuration_sha256="b" * 64)
            folder = worker.path(binding)
            folder.mkdir()
            atomic_json(folder / "receipt.json", dict(binding, state="pending", avatar_sha256=None))
            try:
                with patch("rt1_musetalk_preparation_worker.subprocess.Popen") as launch:
                    self.assertEqual(worker.start(binding, b"x")["state"], "pending")
                    self.assertEqual(worker.cancel(binding)["state"], "pending")
                    with self.assertRaises(RuntimeError):
                        worker.start(dict(binding, job_id="1" * 32), b"x")
                    launch.assert_not_called()
                with self.assertRaises(ValueError):
                    worker.inspect(dict(binding, persona_version=2))
            finally:
                worker.lease.close()

    def test_created_resource_waits_for_live_lease_before_cleanup(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            directory = root / "jobs"
            directory.mkdir(mode=0o700)
            worker = Worker(directory, "a" * 32, "b" * 64, root,
                            "c" * 40, "d" * 64, "e" * 64)
            binding = dict(owner_id="a" * 32, persona_id="person", persona_version=1,
                           job_id="f" * 32, reference_sha256="1" * 64,
                           configuration_sha256="b" * 64)
            folder = worker.path(binding)
            folder.mkdir(mode=0o700)
            (folder / "candidate").mkdir()
            atomic_json(folder / "receipt.json",
                        dict(binding, state="created", avatar_sha256="2" * 64))
            try:
                with (folder / ".live.lock").open("a+b") as lease:
                    fcntl.flock(lease, fcntl.LOCK_SH)
                    self.assertEqual(worker.cancel(binding)["state"], "created")
                    self.assertTrue((folder / "revoked").exists())
                    self.assertTrue((folder / "candidate").exists())
                self.assertEqual(worker.cancel(binding)["state"], "cancelled")
                self.assertFalse((folder / "candidate").exists())
            finally:
                worker.lease.close()

    def test_failed_spawn_cleans_reference_and_persists_terminal_receipt(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            directory = root / "jobs"
            directory.mkdir(mode=0o700)
            worker = Worker(directory, "a" * 32, "b" * 64, root,
                            "c" * 40, "d" * 64, "e" * 64)
            binding = dict(owner_id="a" * 32, persona_id="person", persona_version=1,
                           job_id="f" * 32, reference_sha256=hashlib.sha256(b"x").hexdigest(),
                           configuration_sha256="b" * 64)
            try:
                with patch("rt1_musetalk_preparation_worker.subprocess.Popen",
                           side_effect=OSError("cannot launch")) as launch:
                    self.assertEqual(worker.start(binding, b"x")["state"], "failed")
                    self.assertEqual(worker.start(binding, b"x")["state"], "failed")
                    launch.assert_called_once()
                self.assertFalse((worker.path(binding) / "reference").exists())
                self.assertEqual(worker.inspect(binding)["state"], "failed")
            finally:
                worker.lease.close()

    def test_completed_child_receipt_recovers_without_second_launch(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            directory = root / "jobs"
            directory.mkdir(mode=0o700)
            worker = Worker(directory, "a" * 32, "b" * 64, root,
                            "c" * 40, "d" * 64, "e" * 64)
            binding = dict(owner_id="a" * 32, persona_id="person", persona_version=1,
                           job_id="f" * 32, reference_sha256=hashlib.sha256(b"x").hexdigest(),
                           configuration_sha256="b" * 64)
            folder = worker.path(binding)
            folder.mkdir(mode=0o700)
            (folder / "reference").write_bytes(b"x")
            atomic_json(folder / "receipt.json",
                        dict(binding, state="pending", avatar_sha256=None))
            atomic_json(folder / "completed.json",
                        dict(binding, avatar_sha256="1" * 64, source_revision="c" * 40,
                             models_sha256="d" * 64, environment_sha256="e" * 64))
            try:
                with patch("rt1_musetalk_preparation_worker.prepared_avatar_digest",
                           return_value="1" * 64), patch(
                               "rt1_musetalk_preparation_worker.subprocess.Popen") as launch:
                    self.assertEqual(worker.start(binding, b"x")["state"], "created")
                    launch.assert_not_called()
                self.assertFalse((folder / "reference").exists())
            finally:
                worker.lease.close()

    def test_inherited_lease_protocol_recovers_interrupted_job(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            directory = root / "jobs"
            directory.mkdir(mode=0o700)
            worker = Worker(directory, "a" * 32, "b" * 64, root,
                            "c" * 40, "d" * 64, "e" * 64)
            binding = dict(owner_id="a" * 32, persona_id="person", persona_version=1,
                           job_id="f" * 32, reference_sha256=hashlib.sha256(b"x").hexdigest(),
                           configuration_sha256="b" * 64)
            folder = worker.path(binding)
            folder.mkdir(mode=0o700)
            (folder / "reference").write_bytes(b"x")
            atomic_json(folder / "receipt.json", dict(
                binding, state="pending", avatar_sha256=None, lease_protocol=1))
            try:
                worker.admitted_here.add(binding["job_id"])
                self.assertEqual(worker.inspect(binding)["state"], "pending")
                worker.admitted_here.clear()
                with patch("rt1_musetalk_preparation_worker.subprocess.Popen") as launch:
                    self.assertEqual(worker.inspect(binding)["state"], "failed")
                    self.assertEqual(worker.start(binding, b"x")["state"], "failed")
                    launch.assert_not_called()
                self.assertFalse((folder / "reference").exists())
            finally:
                worker.lease.close()


if __name__ == "__main__":
    unittest.main()
