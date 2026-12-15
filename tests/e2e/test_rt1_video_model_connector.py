"""Selection contract; no GPU or research-model readiness claims."""
import os
import sys
import unittest
from pathlib import Path
from unittest.mock import patch, Mock
sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"scripts"))
import rt1_video_model_connector as connector


class ConnectorTests(unittest.TestCase):
    def test_explicit_musetalk_uses_original_factory(self):
        with patch.dict(os.environ,{"RT1_VIDEO_RENDERER":"musetalk-v15"},clear=True), \
                patch("rt1_musetalk_renderer.create_musetalk_renderer") as create:
            self.assertIs(connector.renderer_from_environment(),create.return_value)
            create.assert_called_once_with()

    def test_unimplemented_model_never_falls_back(self):
        for name in connector.RESEARCH_MODELS:
            with patch.dict(os.environ,{"RT1_VIDEO_RENDERER":name},clear=True), \
                    patch("rt1_musetalk_renderer.create_musetalk_renderer") as create:
                with self.assertRaisesRegex(ValueError,"adapter not installed"):
                    connector.renderer_from_environment()
                create.assert_not_called()

    def test_unconfigured_remains_unconfigured(self):
        with patch.dict(os.environ,{},clear=True):
            self.assertIsNone(connector.renderer_from_environment())

    def test_candidate_binding_and_readiness(self):
        adapter=Mock()
        adapter.persona_identity.return_value=("owner",1)
        adapter.avatar_sha256.return_value="a"*64
        adapter.ready.return_value=True
        self.assertIs(connector.validate_adapter(adapter,persona_id="owner",persona_version=1,
                                                 avatar_sha256="a"*64),adapter)
        with self.assertRaisesRegex(ValueError,"binding mismatch"):
            connector.validate_adapter(adapter,persona_id="owner",persona_version=2,avatar_sha256="a"*64)
        adapter.ready.return_value=False
        with self.assertRaisesRegex(RuntimeError,"readiness"):
            connector.validate_adapter(adapter,persona_id="owner",persona_version=1,avatar_sha256="a"*64)
