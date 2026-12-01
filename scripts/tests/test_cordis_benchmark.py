"""Benchmark sampling rejects inconsistent operating-system observations."""
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'cordis_api_audit'))
from performance_compare import consistent_memory

class MemorySamplingTests(unittest.TestCase):
    def test_first_consistent_sample_is_used_without_rewriting_earlier_values(self):
        samples = iter([dict(rss_bytes=8192,peak_rss_bytes=4096),
                        dict(rss_bytes=8192,peak_rss_bytes=12288)])
        with patch('performance_compare.time.sleep'):
            selected, observations = consistent_memory(lambda:next(samples))
        self.assertEqual(selected, dict(rss_bytes=8192,peak_rss_bytes=12288))
        self.assertEqual(observations[0], dict(rss_bytes=8192,peak_rss_bytes=4096))

    def test_persistent_inconsistency_is_rejected(self):
        calls = []
        def read():
            calls.append(1)
            return dict(rss_bytes=8192,peak_rss_bytes=4096)
        with patch('performance_compare.time.sleep'), self.assertRaisesRegex(ValueError,'after 8 reads'):
            consistent_memory(read)
        self.assertEqual(len(calls),8)

    def test_a_consistent_sample_does_not_trigger_additional_reads(self):
        calls = []
        def read():
            calls.append(1)
            return dict(rss_bytes=4096,peak_rss_bytes=8192)
        selected, observations = consistent_memory(read)
        self.assertEqual(len(calls),1)
        self.assertEqual(observations,[selected])
