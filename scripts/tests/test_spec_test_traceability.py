import importlib.util, unittest
from pathlib import Path
spec = importlib.util.spec_from_file_location('st', 'scripts/check_spec_test_traceability.py')
st = importlib.util.module_from_spec(spec); spec.loader.exec_module(st)

class Traceability(unittest.TestCase):
    def setUp(self):
        self.clauses = {'AK-F-001': 'a', 'AK-F-002': 'b'}
        self.base = {'clauses': ['AK-F-001', 'AK-F-002'], 'required': ['AK-F-001', 'AK-F-002'], 'regression': [], 'pending': {}}

    def test_uncovered_blocks(self):
        f = st.check(self.clauses, None, {'AK-F-001': [('sdv_a.rs','t1')]}, {'sdv_a': {'t1'}}, self.base)
        self.assertTrue(any(x['rule'] == 'uncovered-clause' and x['clause'] == 'AK-F-002' for x in f))

    def test_full_coverage_passes(self):
        cov = {'AK-F-001': [('sdv_a.rs','t1')], 'AK-F-002': [('sdv_a.rs','t2')]}
        self.assertEqual(st.check(self.clauses, None, cov, {'sdv_a': {'t1','t2'}}, self.base), [])

    def test_pending_gap_allowed(self):
        self.base['pending'] = {'AK-F-002': 'todo'}
        f = st.check(self.clauses, None, {'AK-F-001': [('sdv_a.rs','t1')]}, {'sdv_a': {'t1'}}, self.base)
        self.assertEqual(f, [])

    def test_stale_pending_blocks(self):
        self.base['pending'] = {'AK-F-002': 'todo'}
        cov = {'AK-F-001': [('sdv_a.rs','t1')], 'AK-F-002': [('sdv_a.rs','t2')]}
        f = st.check(self.clauses, None, cov, {'sdv_a': {'t1','t2'}}, self.base)
        self.assertTrue(any(x['rule'] == 'stale-pending' for x in f))

    def test_invalid_coverage_blocks(self):
        cov = {'AK-F-001': [('sdv_a.rs','t1')], 'AK-F-002': [('sdv_a.rs','t2')], 'AK-F-999': [('sdv_a.rs','t3')]}
        f = st.check(self.clauses, None, cov, {'sdv_a': {'t1','t2','t3'}}, self.base)
        self.assertTrue(any(x['rule'] == 'invalid-coverage' for x in f))

    def test_spec_drift_blocks(self):
        clauses = {'AK-F-001': 'a', 'AK-F-002': 'b', 'AK-F-003': 'c'}
        cov = {k: [('sdv_a.rs','t_'+k)] for k in clauses}
        f = st.check(clauses, None, cov, {'sdv_a': {'t_'+k for k in clauses}}, self.base)
        self.assertTrue(any(x['rule'] == 'spec-drift' for x in f))

    def test_ghost_test_binding_blocks(self):
        cov = {'AK-F-001': [('sdv_a.rs','ghost')], 'AK-F-002': [('sdv_a.rs','t2')]}
        f = st.check(self.clauses, None, cov, {'sdv_a': {'t2'}}, self.base)
        self.assertTrue(any(x['rule'] in ('uncovered-clause','ghost-test') and x['clause']=='AK-F-001' for x in f))

    def test_bind_sdv_dual_base_on_macro_line(self):
        # sdv_dual!(name, store, { ... }) -- base on the same line as the macro
        lines = ["// covers: AK-F-001, AK-F-002",
                 "sdv_dual!(admit_replay_same_digest, store, {",
                 "    let backend = store();",
                 "})"]
        self.assertEqual(st.bind_coverage(lines), {'AK-F-001': ['admit_replay_same_digest'],
                                                  'AK-F-002': ['admit_replay_same_digest']})

    def test_bind_sdv_dual_base_on_following_line(self):
        # sdv_dual!(\n    name,\n    store, ...) -- base on its own line
        lines = ["// covers: AK-F-001",
                 "#[allow(unused)]",
                 "sdv_dual!(",
                 "    barrier_wait_releases_all,",
                 "    store,",
                 ")"]
        self.assertEqual(st.bind_coverage(lines), {'AK-F-001': ['barrier_wait_releases_all']})

    def test_bind_test_fn_skips_attributes(self):
        lines = ["// covers: AK-F-001",
                 "#[tokio::test]",
                 "#[ignore]",
                 "async fn gate_opens_after_approval() {"]
        self.assertEqual(st.bind_coverage(lines), {'AK-F-001': ['gate_opens_after_approval']})

    def test_pending_comment_does_not_drift_onto_unrelated_code(self):
        # a covers comment followed by a non-test statement must not bind to the next fn
        lines = ["// covers: AK-F-001",
                 "let unrelated = helper();",
                 "fn some_other_test() {}"]
        self.assertEqual(st.bind_coverage(lines), {})

    def test_two_sdv_dual_in_a_row_each_bind_their_own_comment(self):
        lines = ["// covers: AK-F-001",
                 "sdv_dual!(first_case, store, {",
                 "})",
                 "// covers: AK-F-002",
                 "sdv_dual!(",
                 "    second_case,",
                 "    store,",
                 ")"]
        self.assertEqual(st.bind_coverage(lines), {'AK-F-001': ['first_case'], 'AK-F-002': ['second_case']})

    def test_legacy_coverage_inherits_onto_current_clause(self):
        # a test bound to AK-F-009 (historical) also covers MAC-F-006 (current)
        current = {'MAC-F-006': 'gate'}
        base = {'clauses': ['MAC-F-006'], 'required': ['MAC-F-006'], 'regression': [], 'pending': {}}
        cov = {'AK-F-009': [('sdv_gate.rs', 't1')]}
        f = st.check(current, {'AK-F-009': 'gate'}, cov, {'sdv_gate': {'t1'}}, base)
        self.assertEqual(f, [], f)

    def test_legacy_only_binding_does_not_hide_uncovered_current(self):
        # AK-F-004 is not mapped to any MAC-F, so MAC-F-004 stays uncovered
        current = {'MAC-F-004': 'model stream'}
        base = {'clauses': ['MAC-F-004'], 'required': ['MAC-F-004'], 'regression': [], 'pending': {}}
        cov = {'AK-F-004': [('sdv_a.rs', 't1')]}
        f = st.check(current, {'AK-F-004': 'x'}, cov, {'sdv_a': {'t1'}}, base)
        self.assertTrue(any(x['rule'] == 'uncovered-clause' and x['clause'] == 'MAC-F-004' for x in f), f)

    def test_regression_clause_ghost_test_blocks(self):
        # a legacy covers binding whose test no longer exists is reported
        current = {'MAC-F-006': 'gate'}
        base = {'clauses': ['MAC-F-006'], 'required': ['MAC-F-006'], 'regression': ['AK-F-009'], 'pending': {}}
        cov = {'AK-F-009': [('sdv_gate.rs', 'ghost')]}
        f = st.check(current, {'AK-F-009': 'gate'}, cov, {'sdv_gate': set()}, base)
        self.assertTrue(any(x['rule'] == 'ghost-test' and x['clause'] == 'AK-F-009' for x in f), f)

    def test_unknown_covers_id_blocks(self):
        current = {'MAC-F-006': 'gate'}
        base = {'clauses': ['MAC-F-006'], 'required': ['MAC-F-006'], 'regression': [], 'pending': {}}
        cov = {'MAC-F-999': [('sdv_gate.rs', 't1')], 'AK-F-009': [('sdv_gate.rs', 't1')]}
        f = st.check(current, {'AK-F-009': 'gate'}, cov, {'sdv_gate': {'t1'}}, base)
        self.assertTrue(any(x['rule'] == 'invalid-coverage' and x['clause'] == 'MAC-F-999' for x in f), f)

    def test_legacy_set_drift_blocks(self):
        current = {'MAC-F-006': 'gate'}
        base = {'clauses': ['MAC-F-006'], 'required': ['MAC-F-006'], 'regression': ['AK-F-009'], 'pending': {}}
        cov = {'AK-F-009': [('sdv_gate.rs', 't1')]}
        f = st.check(current, {'AK-F-009': 'gate', 'AK-F-010': 'new'}, cov, {'sdv_gate': {'t1'}}, base)
        self.assertTrue(any(x['rule'] == 'spec-drift' and 'legacy' in x['message'] for x in f), f)

    def test_mac_f_row_regex_parses_current_spec_table(self):
        row = "| MAC-F-006 | 提交并执行工具 | 零等待核验代次 | A-CORE-03 | MAC-AC-006 |"
        m = st.MAC_F_ROW.search(row)
        self.assertIsNotNone(m)
        self.assertEqual(m.group(1), "MAC-F-006")
        self.assertEqual(m.group(2), "提交并执行工具")
        self.assertIn("零等待核验代次", m.group(3))
        self.assertEqual(m.group(5), "MAC-AC-006")

    def test_same_name_other_target_does_not_cover(self):
        # sdv_a.rs 标注 t1，但 t1 只存在于 sdv_b 目标 -> 不算覆盖
        cov = {'AK-F-001': [('sdv_a.rs','t1')], 'AK-F-002': [('sdv_a.rs','t2')]}
        per_target = {'sdv_a': {'t2'}, 'sdv_b': {'t1'}}
        f = st.check(self.clauses, None, cov, per_target, self.base)
        self.assertTrue(any(x['clause']=='AK-F-001' and x['rule'] in ('uncovered-clause','ghost-test') for x in f))

if __name__ == '__main__':
    unittest.main()
