import importlib.util, unittest
from unittest import mock
from pathlib import Path
spec = importlib.util.spec_from_file_location('sd', 'scripts/check_service_dependencies.py')
sd = importlib.util.module_from_spec(spec); spec.loader.exec_module(sd)

class ServiceDeps(unittest.TestCase):
    def test_new_required_blocks(self):
        base = [{'plugin': 'p', 'require': ['A'], 'optional': []}]
        cur = {'p': {'require': ['A', 'B'], 'optional': []}}
        self.assertTrue(any(f['rule'] == 'new-required-service' for f in sd.check(cur, base)))

    def test_new_optional_blocks(self):
        base = [{'plugin': 'p', 'require': [], 'optional': ['A']}]
        cur = {'p': {'require': [], 'optional': ['A', 'B']}}
        self.assertTrue(any(f['rule'] == 'new-optional-service' for f in sd.check(cur, base)))

    def test_all_cordis_injection_variants_are_counted(self):
        # require / require_in / require_configured all declare a required slot
        for call in ("require", "require_in", "require_configured"):
            self.assertEqual(sd.REQ.findall(f"ctx.{call}::<Svc>()"), ["Svc"], call)
        # optional / optional_in / optional_configured all declare an optional slot
        for call in ("optional", "optional_in", "optional_configured"):
            self.assertEqual(sd.OPT.findall(f"ctx.{call}::<Svc>()"), ["Svc"], call)
        # the two families must not cross-match
        self.assertEqual(sd.REQ.findall("ctx.optional_in::<Svc>()"), [])
        self.assertEqual(sd.OPT.findall("ctx.require_configured::<Svc>()"), [])

    def test_require_in_alone_cannot_pass_with_empty_baseline(self):
        src = "fn f(ctx: &Context) { ctx.require_in::<Other>(scope); ctx.optional_configured::<Opt>(cfg); }"
        self.assertEqual(sd.REQ.findall(src), ["Other"])
        self.assertEqual(sd.OPT.findall(src), ["Opt"])

    def test_reviewed_absorbs_base_declarations(self):
        base = [{'plugin': 'p', 'require': ['A'], 'optional': []}]
        cur = {'p': {'require': ['A', 'B'], 'optional': ['C']}}
        reviewed = {'p': {'require': ['A', 'B'], 'optional': ['C']}}
        self.assertEqual(sd.check(cur, base, reviewed), [])

    def test_reviewed_still_blocks_decls_beyond_base(self):
        base = [{'plugin': 'p', 'require': ['A'], 'optional': []}]
        cur = {'p': {'require': ['A', 'B', 'D'], 'optional': []}}
        reviewed = {'p': {'require': ['A', 'B'], 'optional': []}}
        f = sd.check(cur, base, reviewed)
        self.assertEqual(len(f), 1, f)
        self.assertEqual(f[0]['rule'], 'new-required-service')
        self.assertIn("['D']", f[0]['message'])

    def test_plugin_declared_on_base_not_unregistered_here(self):
        cur = {'new': {'require': ['A'], 'optional': []}}
        self.assertEqual(sd.check(cur, [], {'new': {'require': ['A'], 'optional': []}}), [])
        self.assertTrue(any(f['rule'] == 'unregistered-service-decl' for f in sd.check(cur, [], {})))

    def test_base_debt_reports_master_declarations_without_blocking(self):
        base = [{'plugin': 'p', 'require': ['A'], 'optional': []}]
        cur = {'p': {'require': ['A', 'B'], 'optional': []}}
        reviewed = {'p': {'require': ['A', 'B'], 'optional': []}}
        self.assertEqual(sd.check(cur, base, reviewed), [])
        debt = sd.base_debt(cur, base, reviewed)
        self.assertEqual(len(debt), 1, debt)
        self.assertIn("['B']", debt[0]['message'])

    def test_base_debt_empty_when_within_baseline(self):
        base = [{'plugin': 'p', 'require': ['A'], 'optional': []}]
        reviewed = {'p': {'require': ['A'], 'optional': []}}
        self.assertEqual(sd.base_debt({}, base, reviewed), [])

    def test_main_is_measurement_only_by_default_and_blocks_with_enforce(self):
        import contextlib, io, json, tempfile
        with tempfile.TemporaryDirectory() as d:
            baseline = Path(d) / "b.json"
            baseline.write_text(json.dumps({"plugins": [{"plugin": "p", "require": ["A"], "optional": []}]}), encoding="utf-8")
            # every git call fails -> resolve_base() finds no base -> strict path,
            # so the new declaration surfaces as a real finding (not base-debt)
            fail = mock.Mock(returncode=1, stdout="", stderr="")
            with mock.patch.object(sd, "measure", return_value={"p": {"require": ["A", "B"], "optional": []}}), \
                 mock.patch.object(sd, "BASELINE_PATH", baseline), \
                 mock.patch.object(sd.subprocess, "run", return_value=fail), \
                 mock.patch.dict(sd.os.environ, {"RATCHET_BASE_REF": ""}), \
                 contextlib.redirect_stdout(io.StringIO()) as out:
                rc_default = sd.main([])
                self.assertIn("[note:new-required-service]", out.getvalue())
                rc_enforce = sd.main(["--enforce"])
                self.assertIn("[finding:new-required-service]", out.getvalue())
            self.assertEqual((rc_default, rc_enforce), (0, 1))

    def test_shrink_passes(self):
        base = [{'plugin': 'p', 'require': ['A', 'B'], 'optional': ['C']}]
        cur = {'p': {'require': ['A'], 'optional': []}}
        self.assertEqual(sd.check(cur, base), [])

    def test_stale_blocks(self):
        base = [{'plugin': 'gone', 'require': ['A'], 'optional': []}]
        self.assertTrue(any(f['rule'] == 'stale-service-baseline' for f in sd.check({}, base)))

    def test_unregistered_blocks(self):
        cur = {'new': {'require': ['A'], 'optional': []}}
        self.assertTrue(any(f['rule'] == 'unregistered-service-decl' for f in sd.check(cur, [])))

if __name__ == '__main__':
    unittest.main()
