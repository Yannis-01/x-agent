import importlib.util, unittest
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
