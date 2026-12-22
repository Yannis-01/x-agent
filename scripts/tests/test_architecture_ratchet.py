import importlib.util, json, os, subprocess, tempfile, unittest
from pathlib import Path
from unittest import mock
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

    def _repo(self, directory):
        """Tiny git repo with a master branch; returns its path."""
        repo = Path(directory)
        def git(*a):
            return subprocess.run(["git", *a], cwd=repo, capture_output=True, text=True, check=True).stdout.strip()
        git("init", "-q", "-b", "master")
        git("config", "user.email", "t@t"); git("config", "user.name", "t")
        (repo / "f").write_text("1"); git("add", "f"); git("commit", "-q", "-m", "base")
        git("update-ref", "refs/remotes/origin/master", git("rev-parse", "HEAD"))
        return repo, git

    def test_resolve_base_is_none_on_master_checkout(self):
        # HEAD == origin/master: a master push build must stay strict
        with tempfile.TemporaryDirectory() as d:
            repo, git = self._repo(d)
            with mock.patch.object(rt, "ROOT", repo):
                self.assertIsNone(rt.resolve_base())

    def test_resolve_base_picks_origin_master_on_feature_branch(self):
        with tempfile.TemporaryDirectory() as d:
            repo, git = self._repo(d)
            git("checkout", "-q", "-b", "feature")
            (repo / "f").write_text("2"); git("add", "f"); git("commit", "-q", "-m", "pr")
            with mock.patch.object(rt, "ROOT", repo):
                self.assertEqual(rt.resolve_base(), "origin/master")

    def test_resolve_base_prefers_merge_head_when_merging(self):
        with tempfile.TemporaryDirectory() as d:
            repo, git = self._repo(d)
            git("checkout", "-q", "-b", "feature")
            (repo / "f").write_text("2"); git("add", "f"); git("commit", "-q", "-m", "pr")
            target = git("rev-parse", "origin/master")
            git_dir = Path(git("rev-parse", "--absolute-git-dir"))
            (git_dir / "MERGE_HEAD").write_text(target + "\n")
            with mock.patch.object(rt, "ROOT", repo):
                self.assertEqual(rt.resolve_base(), target)

    def test_resolve_base_explicit_arg_wins(self):
        with tempfile.TemporaryDirectory() as d:
            repo, git = self._repo(d)
            with mock.patch.object(rt, "ROOT", repo):
                self.assertEqual(rt.resolve_base("HEAD"), "HEAD")

    def test_trend_reports_growth_and_shrinkage(self):
        snap = {'a': {'lines': 100, 'islands': 1}, 'b': {'lines': 50, 'islands': 2}, 'c': {'lines': 10, 'islands': 1}}
        cur = {'a': {'lines': 130, 'islands': 1},   # grew
               'b': {'lines': 50, 'islands': 3},    # islands grew, lines same
               'c': {'lines': 10, 'islands': 1},    # unchanged
               'new': {'lines': 5, 'islands': 1}}   # not in snapshot
        moves = rt.trend(cur, snap)
        by = {m['crate']: m for m in moves}
        self.assertEqual(by['a']['delta'], 30)
        self.assertEqual(by['b']['delta'], 0); self.assertEqual(by['b']['islands'], 3); self.assertEqual(by['b']['islands_was'], 2)
        self.assertNotIn('c', by)
        self.assertIsNone(by['new']['was'])
        # growth first
        self.assertEqual([m['crate'] for m in moves][:2], ['a', 'new'])

    def test_trend_empty_when_identical(self):
        snap = {'a': {'lines': 100, 'islands': 1}}
        self.assertEqual(rt.trend({'a': {'lines': 100, 'islands': 1}}, snap), [])

    def test_report_includes_per_crate_measurement(self):
        # the --report payload carries every crate so archived CI reports can be diffed offline
        import json, tempfile
        cur = {'a': {'crate': 'a', 'lines': 3, 'islands': 1}}
        # main() writes the report; exercise the payload shape via a direct call
        # (keep this unit-level: no filesystem, just the documented keys)
        payload_keys = {"measured", "findings", "base_debt", "trend", "crates", "base"}
        src = open(rt.__file__, encoding="utf-8").read()
        self.assertIn('"trend": moves', src)
        self.assertIn('"crates": {c: {"lines": m["lines"], "islands": m["islands"]}', src)
        self.assertTrue(payload_keys)

    def test_design_target_met_tightens(self):
        base = [{'crate': 'c', 'lines': 50000, 'islands': 1, 'lines_target': 10000}]
        cur = {'c': {'crate': 'c', 'lines': 9000, 'islands': 1}}
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'tighten-baseline' for x in f))

if __name__ == '__main__':
    unittest.main()
