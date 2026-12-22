import importlib.util, json, os, subprocess, tempfile, unittest
from pathlib import Path
from unittest import mock
from unittest.mock import patch
spec = importlib.util.spec_from_file_location('ratchet', 'scripts/check_architecture_ratchet.py')
rt = importlib.util.module_from_spec(spec); spec.loader.exec_module(rt)

class Ratchet(unittest.TestCase):
    def test_growth_blocks(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
        cur = {'c': {'crate': 'c', 'lines': 120, 'islands': 1}}
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'size-growth' for x in f))

    def test_shrink_passes(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
        cur = {'c': {'crate': 'c', 'lines': 50, 'islands': 1, 'pub_fanout': 1}}
        self.assertEqual(rt.check(cur, base), [])

    def test_island_growth_blocks(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 3}]
        cur = {'c': {'crate': 'c', 'lines': 100, 'islands': 4}}
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'island-growth' for x in f))

    def test_single_island_growth_blocks(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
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
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
        cur = {'c': {'crate': 'c', 'lines': 130, 'islands': 1}}
        reviewed = {'c': {'lines': 130, 'islands': 1}}
        self.assertEqual(rt.check(cur, base, reviewed), [])

    def test_reviewed_floor_still_blocks_growth_beyond_base(self):
        # master grew c to 130; PR adds 5 more -> blocked for the 5 only
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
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
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
        cur = {'c': {'crate': 'c', 'lines': 101, 'islands': 1}}
        self.assertTrue(any(x['rule'] == 'size-growth' for x in rt.check(cur, base)))

    def test_base_debt_reports_master_growth_without_blocking(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
        cur = {'c': {'crate': 'c', 'lines': 130, 'islands': 1}}
        reviewed = {'c': {'lines': 130, 'islands': 1}}
        self.assertEqual(rt.check(cur, base, reviewed), [])          # does not block
        debt = rt.base_debt(cur, base, reviewed)
        self.assertEqual(len(debt), 1, debt)
        self.assertEqual(debt[0]['rule'], 'base-debt')
        self.assertIn('+30', debt[0]['message'])

    def test_base_debt_is_empty_when_master_within_baseline(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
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
        """Tiny git repo with a master branch; returns its path.

        Git environment variables inherited from an outer checkout (GIT_DIR,
        GIT_WORK_TREE, GIT_INDEX_FILE, ...) are stripped so every command acts on
        the temporary repository only; RATCHET_BASE_REF is cleared so the caller's
        configuration cannot short-circuit resolve_base().
        """
        repo = Path(directory)
        env = {k: v for k, v in os.environ.items()
               if not (k.startswith("GIT_") or k == "RATCHET_BASE_REF")}
        self._clean_env = env
        def git(*a):
            return subprocess.run(["git", *a], cwd=repo, env=env, capture_output=True,
                                  text=True, check=True).stdout.strip()
        saved = os.environ.pop("RATCHET_BASE_REF", None)
        if saved is not None:
            self.addCleanup(os.environ.__setitem__, "RATCHET_BASE_REF", saved)
        git("init", "-q", "-b", "master")
        git("config", "user.email", "t@t"); git("config", "user.name", "t")
        (repo / "f").write_text("1"); git("add", "f"); git("commit", "-q", "-m", "base")
        git("update-ref", "refs/remotes/origin/master", git("rev-parse", "HEAD"))
        return repo, git

    def test_resolve_base_is_none_on_master_checkout(self):
        # HEAD == origin/master: a master push build must stay strict
        with tempfile.TemporaryDirectory() as d:
            repo, git = self._repo(d)
            with mock.patch.object(rt, "ROOT", repo), mock.patch.dict(os.environ, self._clean_env, clear=True):
                self.assertIsNone(rt.resolve_base())

    def test_resolve_base_picks_origin_master_on_feature_branch(self):
        with tempfile.TemporaryDirectory() as d:
            repo, git = self._repo(d)
            git("checkout", "-q", "-b", "feature")
            (repo / "f").write_text("2"); git("add", "f"); git("commit", "-q", "-m", "pr")
            with mock.patch.object(rt, "ROOT", repo), mock.patch.dict(os.environ, self._clean_env, clear=True):
                self.assertEqual(rt.resolve_base(), "origin/master")

    def test_resolve_base_is_none_when_branch_forked_before_master_moved(self):
        # feature branched from master, then master received a commit the branch
        # does not contain: merge-base != origin/master, so no base may be borrowed
        with tempfile.TemporaryDirectory() as d:
            repo, git = self._repo(d)
            git("checkout", "-q", "-b", "feature")
            (repo / "f").write_text("2"); git("add", "f"); git("commit", "-q", "-m", "pr")
            git("checkout", "-q", "master")
            (repo / "f").write_text("3"); git("add", "f"); git("commit", "-q", "-m", "master moved")
            git("update-ref", "refs/remotes/origin/master", git("rev-parse", "HEAD"))
            git("checkout", "-q", "feature")
            with mock.patch.object(rt, "ROOT", repo), mock.patch.dict(os.environ, self._clean_env, clear=True):
                self.assertIsNone(rt.resolve_base())

    def test_resolve_base_prefers_merge_head_when_merging(self):
        with tempfile.TemporaryDirectory() as d:
            repo, git = self._repo(d)
            git("checkout", "-q", "-b", "feature")
            (repo / "f").write_text("2"); git("add", "f"); git("commit", "-q", "-m", "pr")
            target = git("rev-parse", "origin/master")
            git_dir = Path(git("rev-parse", "--absolute-git-dir"))
            (git_dir / "MERGE_HEAD").write_text(target + "\n")
            with mock.patch.object(rt, "ROOT", repo), mock.patch.dict(os.environ, self._clean_env, clear=True):
                self.assertEqual(rt.resolve_base(), target)

    def test_resolve_base_explicit_arg_wins(self):
        with tempfile.TemporaryDirectory() as d:
            repo, git = self._repo(d)
            with mock.patch.object(rt, "ROOT", repo), mock.patch.dict(os.environ, self._clean_env, clear=True):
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

    def test_trend_reports_removed_crate_as_negative_delta(self):
        snap = {"gone": {"lines": 500, "islands": 2}, "kept": {"lines": 10, "islands": 1}}
        cur = {"kept": {"lines": 10, "islands": 1}}
        moves = rt.trend(cur, snap)
        self.assertEqual(len(moves), 1)
        self.assertEqual(moves[0]["crate"], "gone")
        self.assertIsNone(moves[0]["lines"])
        self.assertEqual(moves[0]["delta"], -500)

    def test_trend_empty_when_identical(self):
        snap = {'a': {'lines': 100, 'islands': 1}}
        self.assertEqual(rt.trend({'a': {'lines': 100, 'islands': 1}}, snap), [])

    def test_malformed_snapshot_is_reported_not_fatal(self):
        # a string where an int belongs must not raise out of main(); the ratchet
        # verdict and the report are still produced
        import contextlib, io, json, tempfile
        with tempfile.TemporaryDirectory() as d:
            snap = Path(d) / "architecture_snapshot.json"
            snap.write_text(json.dumps({"crates": {"x": {"lines": "100", "islands": 1}}}), encoding="utf-8")
            report = Path(d) / "report.json"
            baseline = Path(d) / "baseline.json"
            baseline.write_text(json.dumps({"crates": [{"crate": "x", "lines": 10, "islands": 1, "pub_fanout": 0}]}), encoding="utf-8")
            with mock.patch.object(rt, "SNAPSHOT_PATH", snap), \
                 mock.patch.object(rt, "BASELINE_PATH", baseline), \
                 mock.patch.object(rt, "measure", return_value={"x": {"crate": "x", "lines": 5, "islands": 1}}), \
                 mock.patch.object(rt, "resolve_base", return_value=None), \
                 contextlib.redirect_stdout(io.StringIO()) as out:
                rc = rt.main(["--report", str(report)])
            self.assertEqual(rc, 0)
            self.assertIn("warning:trend-snapshot", out.getvalue())
            data = json.loads(report.read_text(encoding="utf-8"))
            self.assertEqual(data["findings"], [])
            self.assertTrue(data["trend_error"])

    def test_load_snapshot_rejects_wrong_types(self):
        import json, tempfile
        with tempfile.TemporaryDirectory() as d:
            snap = Path(d) / "architecture_snapshot.json"
            snap.write_text(json.dumps({"crates": {"x": {"lines": 1.5}}}), encoding="utf-8")
            with mock.patch.object(rt, "SNAPSHOT_PATH", snap):
                with self.assertRaises(ValueError) as ctx:
                    rt._load_snapshot()
            self.assertIn("x.lines", str(ctx.exception))

    def test_report_includes_per_crate_measurement(self):
        # drive main() with a temp report path and inspect the JSON it wrote
        import contextlib, io, json, tempfile
        cur = {"crates/x": {"crate": "crates/x", "lines": 130, "islands": 1}}
        snap = {"crates/x": {"lines": 100, "islands": 1}}
        with tempfile.TemporaryDirectory() as d:
            report = Path(d) / "report.json"
            snapshot = Path(d) / "architecture_snapshot.json"
            snapshot.write_text(json.dumps({"crates": snap}), encoding="utf-8")
            with mock.patch.object(rt, "measure", return_value=cur), \
                 mock.patch.object(rt, "resolve_base", return_value=None), \
                 mock.patch.object(rt, "SNAPSHOT_PATH", snapshot), \
                 mock.patch.object(rt, "BASELINE_PATH", Path(d) / "baseline.json"), \
                 contextlib.redirect_stdout(io.StringIO()):
                (Path(d) / "baseline.json").write_text(json.dumps(
                    {"crates": [{"crate": "crates/x", "lines": 200, "islands": 1, "pub_fanout": 0}]}), encoding="utf-8")
                rc = rt.main(["--report", str(report)])
            self.assertEqual(rc, 0)
            data = json.loads(report.read_text(encoding="utf-8"))
            self.assertEqual(data["crates"]["crates/x"], {"lines": 130, "islands": 1, "pub_fanout": 0})
            self.assertEqual(data["trend"][0]["delta"], 30)
            self.assertIsNone(data["trend_error"])

    def test_fanout_growth_blocks_when_baseline_has_field(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 3}]
        cur = {'c': {'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 4}}
        f = rt.check(cur, base)
        self.assertEqual([x['rule'] for x in f], ['fanout-growth'], f)

    def test_legacy_entry_without_fanout_exempt_only_when_on_base(self):
        # a legacy entry lacking pub_fanout is tolerated only if the base ref
        # already knows the crate; a crate registered by this change must declare it
        base = [{'crate': 'c', 'lines': 100, 'islands': 1}]          # legacy: no pub_fanout
        cur = {'c': {'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}}
        self.assertEqual(rt.check(cur, base, reviewed={'c': {'lines': 100, 'islands': 1}}), [])
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'missing-fanout-baseline' for x in f), f)

    def test_newly_registered_crate_requires_fanout(self):
        base = [{'crate': 'new', 'lines': 5, 'islands': 1}]
        cur = {'new': {'crate': 'new', 'lines': 5, 'islands': 1, 'pub_fanout': 2}}
        f = rt.check(cur, base)
        self.assertEqual([x['rule'] for x in f], ['missing-fanout-baseline'])

    def test_fanout_absorbed_from_reviewed_base(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 3}]
        cur = {'c': {'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 5}}
        reviewed = {'c': {'lines': 100, 'islands': 1, 'pub_fanout': 5}}
        self.assertEqual(rt.check(cur, base, reviewed), [])
        self.assertTrue(any('pub_fanout' in n['message'] for n in rt.base_debt(cur, base, reviewed)))

    def test_base_debt_blocking_emits_findings_with_align_hint(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
        cur = {'c': {'crate': 'c', 'lines': 130, 'islands': 1}}
        reviewed = {'c': {'lines': 130, 'islands': 1}}
        notes = rt.base_debt(cur, base, reviewed, blocking=True)
        self.assertEqual(notes[0]['rule'], 'stale-baseline-floor')
        self.assertIn('align baseline to 130', notes[0]['message'])

    def test_trend_reports_fanout_change(self):
        snap = {'c': {'lines': 10, 'islands': 1, 'pub_fanout': 2}}
        cur = {'c': {'lines': 10, 'islands': 1, 'pub_fanout': 3}}
        moves = rt.trend(cur, snap)
        self.assertEqual(moves[0]['delta'], 0)
        self.assertEqual((moves[0]['fanout_was'], moves[0]['fanout']), (2, 3))

    # ---- !870: Jenkins merges the PR into the target, so MERGE_HEAD is the PR ----
    def test_premerge_compares_against_target_in_both_directions(self):
        source, target = 'a' * 40, 'b' * 40
        env = {'CI_EVENT': 'merge_request', 'CI_HEAD_SHA': source, 'RATCHET_BASE_REF': ''}
        with tempfile.TemporaryDirectory() as tmp, patch.object(rt, 'ROOT', Path(tmp)), \
                patch.dict(rt.os.environ, env), patch.object(rt, '_git') as git:
            merge_head = rt.ROOT / '.git' / 'MERGE_HEAD'
            merge_head.parent.mkdir()
            git.return_value.returncode = 0
            git.return_value.stdout = str(rt.ROOT / '.git') + '\n'
            # absolute-git-dir answer first, then rev-parse HEAD
            git.side_effect = [mock.Mock(returncode=0, stdout=str(rt.ROOT / '.git') + '\n'),
                               mock.Mock(returncode=0, stdout=target + '\n')]
            merge_head.write_text(source + '\n', encoding='utf-8')
            self.assertEqual(rt.resolve_base(), target)
            # A local merge of master into the PR has the opposite orientation.
            git.side_effect = [mock.Mock(returncode=0, stdout=str(rt.ROOT / '.git') + '\n')]
            merge_head.write_text(target + '\n', encoding='utf-8')
            self.assertEqual(rt.resolve_base(), target)

    def test_premerge_keeps_explicit_base_overrides(self):
        with patch.dict(rt.os.environ, {'RATCHET_BASE_REF': 'pinned'}), patch.object(rt, '_git') as git:
            git.return_value.returncode = 0
            self.assertEqual(rt.resolve_base('override'), 'override')
            self.assertEqual(rt.resolve_base(), 'pinned')

    # ---- MR868-011: debt blocking uses the merge result, not the base snapshot ----
    def test_blocking_debt_ignores_debt_the_change_already_paid(self):
        base = [{'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}]
        cur = {'c': {'crate': 'c', 'lines': 100, 'islands': 1, 'pub_fanout': 1}}   # shrunk back
        reviewed = {'c': {'lines': 130, 'islands': 1, 'pub_fanout': 1}}            # master was at 130
        self.assertEqual(rt.base_debt(cur, base, reviewed, blocking=True), [])

    def test_blocking_debt_ignores_crate_deleted_by_the_change(self):
        reviewed = {'gone': {'lines': 500, 'islands': 1, 'pub_fanout': 0}}
        self.assertEqual(rt.base_debt({}, [], reviewed, blocking=True), [])
        # non-blocking still reports it so master's debt stays visible
        self.assertTrue(rt.base_debt({}, [], reviewed, blocking=False))

    # ---- MR868-012: baseline_edited compares content actually read ----
    def test_baseline_edited_detects_worktree_only_change(self):
        import json as _json
        with tempfile.TemporaryDirectory() as d:
            repo = Path(d); subprocess.run(["git", "init", "-q", str(repo)], check=True)
            subprocess.run(["git", "-C", str(repo), "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "base"], check=True)
            base = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
            (repo / "scripts").mkdir(); (repo / "scripts/architecture_ratchet.json").write_text(
                _json.dumps({"crates": [{"crate": "c", "lines": 1, "islands": 1, "pub_fanout": 0}]}), encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "-A"], check=True)
            subprocess.run(["git", "-C", str(repo), "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "baseline"], check=True)
            head = subprocess.run(["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
            with patch.object(rt, "ROOT", repo), patch.object(rt, "BASELINE_PATH", repo / "scripts/architecture_ratchet.json"):
                same = [{"crate": "c", "lines": 1, "islands": 1, "pub_fanout": 0}]
                edited = [{"crate": "c", "lines": 2, "islands": 1, "pub_fanout": 0}]
                self.assertFalse(rt.baseline_edited(head, same))
                # the work tree value differs from the committed one -> detected even without a commit
                self.assertTrue(rt.baseline_edited(head, edited))
                # base has no baseline file at all -> counts as edited
                self.assertTrue(rt.baseline_edited(base, same))

    # ---- MR868-007/008: pub_fanout source-module accounting ----
    def test_pub_fanout_counts_multi_level_reexport_source(self):
        import importlib.util as _il
        spec = _il.spec_from_file_location("co", Path(rt.__file__).parent / "analyze_cohesion.py")
        co = _il.module_from_spec(spec); spec.loader.exec_module(co)
        with tempfile.TemporaryDirectory() as d:
            crate = Path(d) / "c"; (crate / "src").mkdir(parents=True)
            (crate / "Cargo.toml").write_text('[package]\nname="x"\n', encoding="utf-8")
            (crate / "src/lib.rs").write_text("mod a;\npub use a::inner::A;\n", encoding="utf-8")
            (crate / "src/a.rs").write_text("pub mod inner { pub struct A; }\n", encoding="utf-8")
            self.assertEqual(co.analyze_crate(crate)["pub_fanout"], 1)

    def test_pub_fanout_ignores_pub_use_inside_inline_module(self):
        import importlib.util as _il
        spec = _il.spec_from_file_location("co", Path(rt.__file__).parent / "analyze_cohesion.py")
        co = _il.module_from_spec(spec); spec.loader.exec_module(co)
        with tempfile.TemporaryDirectory() as d:
            crate = Path(d) / "c"; (crate / "src").mkdir(parents=True)
            (crate / "Cargo.toml").write_text('[package]\nname="x"\n', encoding="utf-8")
            (crate / "src/lib.rs").write_text(
                "mod a;\nmod private {\n    pub use crate::a::A;\n}\n", encoding="utf-8")
            (crate / "src/a.rs").write_text("pub struct A;\n", encoding="utf-8")
            self.assertEqual(co.analyze_crate(crate)["pub_fanout"], 0)

    # ---- MR868-010/014/015: checkout_design safety ----
    def test_checkout_design_refuses_foreign_nonempty_dir(self):
        import importlib.util as _il
        spec = _il.spec_from_file_location("cd", Path(rt.__file__).parent / "checkout_design.py")
        cd = _il.module_from_spec(spec); spec.loader.exec_module(cd)
        with tempfile.TemporaryDirectory() as d:
            dest = Path(d) / "dest"; dest.mkdir(); (dest / "precious.txt").write_text("x")
            rc = cd.main(["--dest", str(dest)])
            self.assertEqual(rc, 2)
            self.assertTrue((dest / "precious.txt").exists())

    def test_design_target_met_tightens(self):
        base = [{'crate': 'c', 'lines': 50000, 'islands': 1, 'lines_target': 10000}]
        cur = {'c': {'crate': 'c', 'lines': 9000, 'islands': 1}}
        f = rt.check(cur, base)
        self.assertTrue(any(x['rule'] == 'tighten-baseline' for x in f))

if __name__ == '__main__':
    unittest.main()
