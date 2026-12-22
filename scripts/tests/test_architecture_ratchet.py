import importlib.util, json, tempfile, unittest
from pathlib import Path
from unittest.mock import patch
spec = importlib.util.spec_from_file_location('ratchet', 'scripts/check_architecture_ratchet.py')
rt = importlib.util.module_from_spec(spec); spec.loader.exec_module(rt)

class Ratchet(unittest.TestCase):
    def test_premerge_compares_against_target_in_both_directions(self):
        source, target = 'a' * 40, 'b' * 40
        env = {'CI_EVENT': 'merge_request', 'CI_HEAD_SHA': source, 'RATCHET_BASE_REF': ''}
        with tempfile.TemporaryDirectory() as tmp, patch.object(rt, 'ROOT', Path(tmp)), \
                patch.dict(rt.os.environ, env), patch.object(rt, '_git') as git:
            merge_head = rt.ROOT / '.git' / 'MERGE_HEAD'
            merge_head.parent.mkdir()
            git.return_value.returncode = 0
            git.return_value.stdout = target + '\n'
            # Jenkins checks out the target, then merges the PR without committing.
            merge_head.write_text(source + '\n', encoding='utf-8')
            self.assertEqual(rt.resolve_base(), target)
            git.assert_called_once_with('rev-parse', '--verify', 'HEAD', check=False)
            # A local merge of master into the PR has the opposite orientation.
            git.reset_mock()
            merge_head.write_text(target + '\n', encoding='utf-8')
            self.assertEqual(rt.resolve_base(), target)
            git.assert_not_called()

    def test_premerge_keeps_explicit_base_overrides(self):
        with patch.dict(rt.os.environ, {'RATCHET_BASE_REF': 'pinned'}), patch.object(rt, '_git') as git:
            git.return_value.returncode = 0
            self.assertEqual(rt.resolve_base('override'), 'override')
            self.assertEqual(rt.resolve_base(), 'pinned')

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

    def test_reviewed_floor_absorbs_base_growth(self):
        # master grew c to 130 (already reviewed there); PR keeps it at 130 -> ok
        base = [{'crate': 'c', 'lines': 100, 'islands': 1}]
        cur = {'c': {'crate': 'c', 'lines': 130, 'islands': 1}}
        reviewed = {'c': {'lines': 130, 'islands': 1}}
        self.assertEqual(rt.check(cur, base, reviewed), [])

    def test_reviewed_floor_still_blocks_growth_beyond_base(self):
        # master grew c to 130; PR adds 5 more -> blocked for the 5 only
        base = [{'crate': 'c', 'lines': 100, 'islands': 1}]
        cur = {'c': {'crate': 'c', 'lines': 135, 'islands': 1}}
        reviewed = {'c': {'lines': 130, 'islands': 1}}
        f = rt.check(cur, base, reviewed)
        self.assertEqual(len(f), 1, f)
        self.assertEqual(f[0]['rule'], 'size-growth')
        self.assertIn('+5', f[0]['message'])

    def test_reviewed_island_growth_absorbed_but_not_extra(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 2}]
        reviewed = {'c': {'lines': 100, 'islands': 3}}
        self.assertEqual(rt.check({'c': {'crate': 'c', 'lines': 100, 'islands': 3}}, base, reviewed), [])
        f = rt.check({'c': {'crate': 'c', 'lines': 100, 'islands': 4}}, base, reviewed)
        self.assertTrue(any(x['rule'] == 'island-growth' for x in f), f)

    def test_crate_registered_on_base_is_not_unregistered_here(self):
        cur = {'new': {'crate': 'new', 'lines': 10, 'islands': 1}}
        reviewed = {'new': {'lines': 10, 'islands': 1}}
        # baseline file on this branch may lag; master already registered it
        self.assertEqual(rt.check(cur, [], reviewed), [])
        # but a crate master does not know still must be registered
        self.assertTrue(any(x['rule'] == 'unregistered-crate' for x in rt.check(cur, [], {})))

    def test_without_reviewed_behaviour_is_unchanged(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1}]
        cur = {'c': {'crate': 'c', 'lines': 101, 'islands': 1}}
        self.assertTrue(any(x['rule'] == 'size-growth' for x in rt.check(cur, base)))

    def test_base_debt_reports_master_growth_without_blocking(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1}]
        cur = {'c': {'crate': 'c', 'lines': 130, 'islands': 1}}
        reviewed = {'c': {'lines': 130, 'islands': 1}}
        self.assertEqual(rt.check(cur, base, reviewed), [])          # does not block
        debt = rt.base_debt(cur, base, reviewed)
        self.assertEqual(len(debt), 1, debt)
        self.assertEqual(debt[0]['rule'], 'base-debt')
        self.assertIn('+30', debt[0]['message'])

    def test_base_debt_is_empty_when_master_within_baseline(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1}]
        reviewed = {'c': {'lines': 100, 'islands': 1}}
        self.assertEqual(rt.base_debt({}, base, reviewed), [])

    def test_base_debt_reports_unregistered_crate_on_base(self):
        reviewed = {'ghost': {'lines': 10, 'islands': 1}}
        debt = rt.base_debt({}, [], reviewed)
        self.assertTrue(any(d['crate'] == 'ghost' and 'not registered' in d['message'] for d in debt), debt)

    def test_base_debt_reports_island_debt(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 2}]
        reviewed = {'c': {'lines': 100, 'islands': 3}}
        debt = rt.base_debt({}, base, reviewed)
        self.assertTrue(any('islands' in d['message'] for d in debt), debt)

    def test_design_target_met_tightens(self):
        base = [{'crate': 'c', 'lines': 50000, 'islands': 1, 'lines_target': 10000}]
        cur = {'c': {'crate': 'c', 'lines': 9000, 'islands': 1}}
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'tighten-baseline' for x in f))

if __name__ == '__main__':
    unittest.main()
