import importlib.util
from io import BytesIO
from pathlib import Path
import struct
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "transcribe_mlx", Path(__file__).resolve().parents[1] / "tools" / "transcribe-mlx.py"
)
transcribe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(transcribe)


class TranscriptionWindowsTest(unittest.TestCase):
    def test_digital_silence_has_no_windows_to_transcribe(self):
        with patch.multiple(transcribe, CHUNK_SAMPLES=4, CONTEXT_SAMPLES=2):
            self.assertEqual(list(transcribe.windows(BytesIO(bytes(22)))), [])

    def test_quiet_samples_keep_source_times_and_speech_context_across_silent_windows(self):
        samples = [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, -1]
        pcm = struct.pack(f"<{len(samples)}h", *samples)
        with patch.multiple(transcribe, CHUNK_SAMPLES=4, CONTEXT_SAMPLES=2):
            windows = list(transcribe.windows(BytesIO(pcm)))
        self.assertEqual(windows, [(4, 8, 2, pcm[4:20]), (12, 14, 10, pcm[20:])])
