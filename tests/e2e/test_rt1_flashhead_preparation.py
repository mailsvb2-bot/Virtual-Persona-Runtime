import hashlib
import sys
import tempfile
import unittest
from io import BytesIO
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"scripts"))
from rt1_musetalk_preparation_worker import Worker
from rt1_flashhead_renderer import REVISION
from rt1_flashhead_preparation import candidate_digest


class FlashHeadPreparationTest(unittest.TestCase):
    def test_existing_worker_create_reconcile_revoke(self):
        from PIL import Image
        with tempfile.TemporaryDirectory() as temp:
            root=Path(temp)
            data=BytesIO()
            Image.new("RGB",(160,160),(20,30,40)).save(data,format="JPEG")
            raw=data.getvalue()
            binding=dict(owner_id="a"*32,job_id="b"*32,persona_id="persona",
                         persona_version=1,configuration_sha256="c"*64,
                         reference_sha256=hashlib.sha256(raw).hexdigest())
            worker=Worker(root,"a"*32,"c"*64,root,REVISION,"d"*64,"e"*64,
                          engine="soulx-flashhead-lite",wav2vec="f"*64)
            try:
                receipt=worker.start(binding,raw)
                self.assertEqual(receipt["state"],"created")
                self.assertEqual(worker.inspect(binding),receipt)
                self.assertEqual(worker.start(binding,raw),receipt)
                folder=root/binding["job_id"]
                self.assertFalse((folder/"reference").exists())
                self.assertEqual(candidate_digest(folder/"candidate"),receipt["avatar_sha256"])
                self.assertEqual(worker.cancel(binding)["state"],"cancelled")
                self.assertFalse((folder/"candidate").exists())
                self.assertTrue((folder/"revoked").exists())
            finally:
                worker.lease.close()
