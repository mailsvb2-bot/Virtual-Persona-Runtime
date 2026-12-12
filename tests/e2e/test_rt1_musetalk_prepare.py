"""CPU guards for offline MuseTalk preparation; no GPU claims."""
import hashlib
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from rt1_musetalk_prepare import prepare


class PreparationTests(unittest.TestCase):
    def test_wrong_reference_denied_before_model_or_process(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "upstream"
            root.mkdir()
            reference = Path(temp) / "face.png"
            reference.write_bytes(b"fixture")
            with patch("rt1_musetalk_prepare.verify_upstream_source") as verify:
                with self.assertRaisesRegex(ValueError, "reference digest"):
                    prepare(root, reference, Path(temp) / "candidate",
                            reference_sha256="a" * 64, revision="b" * 40,
                            models_sha256="c" * 64, environment_sha256="d" * 64,
                            persona_id="owner", persona_version=1)
                verify.assert_not_called()

    def test_existing_destination_never_overwritten(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "upstream"
            root.mkdir()
            reference = Path(temp) / "face.png"
            reference.write_bytes(b"fixture")
            destination = Path(temp) / "candidate"
            destination.mkdir()
            marker = destination / "keep"
            marker.write_bytes(b"keep")
            with self.assertRaisesRegex(ValueError, "already exists"):
                prepare(root, reference, destination,
                        reference_sha256=hashlib.sha256(b"fixture").hexdigest(),
                        revision="b" * 40, models_sha256="c" * 64,
                        environment_sha256="d" * 64, persona_id="owner",
                        persona_version=1)
            self.assertEqual(marker.read_bytes(), b"keep")


if __name__ == "__main__":
    unittest.main()
