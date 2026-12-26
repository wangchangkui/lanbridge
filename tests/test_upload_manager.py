import _paths  # noqa: F401
import io
import os
import struct
import tempfile
import unittest

from db import Database
from upload_manager import PART_SUFFIX, ResumableUploadManager


class DirectUploadTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.db = Database(os.path.join(self.tmp.name, "data"))
        self.save_dir = os.path.join(self.tmp.name, "save")
        os.makedirs(self.save_dir)
        self.db.set_save_dir(self.save_dir)
        self.mgr = ResumableUploadManager(self.db)

    def _payload(self, size):
        return bytes((i * 7 + 3) % 251 for i in range(size))

    def test_out_of_order_chunks_write_directly_and_complete_by_rename(self):
        data = self._payload(10 * 256 * 1024 + 123)
        init = self.mgr.init_upload("fp1", "视频.mp4", len(data), 256 * 1024)
        n, cs = init["total_chunks"], init["chunk_size"]
        self.assertEqual(n, 11)
        parts = [f for f in os.listdir(self.save_dir) if f.endswith(PART_SUFFIX)]
        self.assertEqual(len(parts), 1)
        for idx in [2, 0, 1, 10, 5, 4, 3, 9, 8, 7, 6]:
            chunk = data[idx * cs:(idx + 1) * cs]
            ok, info = self.mgr.save_chunk(init["upload_id"], idx, io.BytesIO(chunk), len(chunk))
            self.assertTrue(ok, info)
        # No per-chunk files were created in the temp session directory.
        sdir = self.mgr._session_dir(init["upload_id"])
        self.assertFalse(any(f.startswith("chunk_") for f in os.listdir(sdir)))
        ok, rec = self.mgr.complete_upload(init["upload_id"])
        self.assertTrue(ok, rec)
        with open(os.path.join(self.save_dir, "视频.mp4"), "rb") as fh:
            self.assertEqual(fh.read(), data)
        self.assertFalse(any(f.endswith(PART_SUFFIX) for f in os.listdir(self.save_dir)))
        self.assertFalse(os.path.isdir(sdir))

    def test_resume_reads_journal_after_restart(self):
        data = self._payload(4 * 256 * 1024)
        init = self.mgr.init_upload("fp2", "a.bin", len(data), 256 * 1024)
        uid, cs = init["upload_id"], init["chunk_size"]
        for idx in (0, 2):
            self.mgr.save_chunk(uid, idx, io.BytesIO(data[idx * cs:(idx + 1) * cs]), cs)
        fresh = ResumableUploadManager(self.db)  # simulate service restart
        again = fresh.init_upload("fp2", "a.bin", len(data), 256 * 1024)
        self.assertEqual(again["upload_id"], uid)
        self.assertEqual(again["uploaded_chunks"], [0, 2])
        self.assertTrue(again["resumed"])
        for idx in (1, 3):
            fresh.save_chunk(uid, idx, io.BytesIO(data[idx * cs:(idx + 1) * cs]), cs)
        ok, _ = fresh.complete_upload(uid)
        self.assertTrue(ok)
        with open(os.path.join(self.save_dir, "a.bin"), "rb") as fh:
            self.assertEqual(fh.read(), data)

    def test_short_chunk_is_rejected_and_not_journaled(self):
        init = self.mgr.init_upload("fp3", "b.bin", 512 * 1024, 256 * 1024)
        ok, info = self.mgr.save_chunk(init["upload_id"], 0, io.BytesIO(b"x" * 100), 100)
        self.assertFalse(ok)
        self.assertEqual(self.mgr.get_upload_status(init["upload_id"])["uploaded_chunks"], [])
        ok, msg = self.mgr.complete_upload(init["upload_id"])
        self.assertFalse(ok)

    def test_cancel_removes_part_file(self):
        init = self.mgr.init_upload("fp4", "c.bin", 1024, 256 * 1024)
        self.mgr.cancel_upload(init["upload_id"])
        self.assertEqual([f for f in os.listdir(self.save_dir) if f.endswith(PART_SUFFIX)], [])

    def test_journal_ignores_torn_tail(self):
        init = self.mgr.init_upload("fp5", "d.bin", 2 * 256 * 1024, 256 * 1024)
        uid = init["upload_id"]
        with open(self.mgr._journal_path(uid), "ab") as fh:
            fh.write(struct.pack("<I", 1) + b"\x00\x01")
        fresh = ResumableUploadManager(self.db)
        self.assertEqual(fresh.get_upload_status(uid)["uploaded_chunks"], [1])


if __name__ == "__main__":
    unittest.main()
