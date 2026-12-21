import importlib.util, json, tempfile, unittest
from pathlib import Path
spec = importlib.util.spec_from_file_location('ratchet', 'scripts/check_architecture_ratchet.py')
rt = importlib.util.module_from_spec(spec); spec.loader.exec_module(rt)

class Ratchet(unittest.TestCase):
    def test_growth_blocks(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1}]
        cur = {'c': {'crate': 'c', 'lines': 120, 'islands': 1}}
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'size-growth' for x in f))

    def test_shrink_passes(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1}]
        cur = {'c': {'crate': 'c', 'lines': 80, 'islands': 1}}
        self.assertEqual(rt.check(cur, base), [])

    def test_island_growth_blocks(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 3}]
        cur = {'c': {'crate': 'c', 'lines': 100, 'islands': 4}}
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'island-growth' for x in f))

    def test_single_island_growth_blocks(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1}]
        cur = {'c': {'crate': 'c', 'lines': 100, 'islands': 2}}
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'island-growth' for x in f))

    def test_stale_baseline_blocks(self):
        base = [{'crate': 'gone', 'lines': 100, 'islands': 1}]
        self.assertTrue(any(x['rule'] == 'stale-baseline' for x in rt.check({}, base)))

    def test_new_crate_must_register(self):
        cur = {'new': {'crate': 'new', 'lines': 10, 'islands': 1}}
        self.assertTrue(any(x['rule'] == 'unregistered-crate' for x in rt.check(cur, [])))

    def test_design_target_met_tightens(self):
        base = [{'crate': 'c', 'lines': 50000, 'islands': 1, 'lines_target': 10000}]
        cur = {'c': {'crate': 'c', 'lines': 9000, 'islands': 1}}
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'tighten-baseline' for x in f))

if __name__ == '__main__':
    unittest.main()
