import importlib.util, unittest
from pathlib import Path
spec = importlib.util.spec_from_file_location('st', 'scripts/check_spec_test_traceability.py')
st = importlib.util.module_from_spec(spec); spec.loader.exec_module(st)

class Traceability(unittest.TestCase):
    def setUp(self):
        self.clauses = {'AK-F-001': 'a', 'AK-F-002': 'b'}
        self.base = {'clauses': ['AK-F-001', 'AK-F-002'], 'required': ['AK-F-001', 'AK-F-002'], 'pending': {}}

    def test_uncovered_blocks(self):
        f = st.check(self.clauses, {'AK-F-001': [('sdv_a.rs','t1')]}, {'sdv_a': {'t1'}}, self.base)
        self.assertTrue(any(x['rule'] == 'uncovered-clause' and x['clause'] == 'AK-F-002' for x in f))

    def test_full_coverage_passes(self):
        cov = {'AK-F-001': [('sdv_a.rs','t1')], 'AK-F-002': [('sdv_a.rs','t2')]}
        self.assertEqual(st.check(self.clauses, cov, {'sdv_a': {'t1','t2'}}, self.base), [])

    def test_pending_gap_allowed(self):
        self.base['pending'] = {'AK-F-002': 'todo'}
        f = st.check(self.clauses, {'AK-F-001': [('sdv_a.rs','t1')]}, {'sdv_a': {'t1'}}, self.base)
        self.assertEqual(f, [])

    def test_stale_pending_blocks(self):
        self.base['pending'] = {'AK-F-002': 'todo'}
        cov = {'AK-F-001': [('sdv_a.rs','t1')], 'AK-F-002': [('sdv_a.rs','t2')]}
        f = st.check(self.clauses, cov, {'sdv_a': {'t1','t2'}}, self.base)
        self.assertTrue(any(x['rule'] == 'stale-pending' for x in f))

    def test_invalid_coverage_blocks(self):
        cov = {'AK-F-001': [('sdv_a.rs','t1')], 'AK-F-002': [('sdv_a.rs','t2')], 'AK-F-999': [('sdv_a.rs','t3')]}
        f = st.check(self.clauses, cov, {'sdv_a': {'t1','t2','t3'}}, self.base)
        self.assertTrue(any(x['rule'] == 'invalid-coverage' for x in f))

    def test_spec_drift_blocks(self):
        clauses = {'AK-F-001': 'a', 'AK-F-002': 'b', 'AK-F-003': 'c'}
        cov = {k: [('sdv_a.rs','t_'+k)] for k in clauses}
        f = st.check(clauses, cov, {'sdv_a': {'t_'+k for k in clauses}}, self.base)
        self.assertTrue(any(x['rule'] == 'spec-drift' for x in f))

    def test_ghost_test_binding_blocks(self):
        cov = {'AK-F-001': [('sdv_a.rs','ghost')], 'AK-F-002': [('sdv_a.rs','t2')]}
        f = st.check(self.clauses, cov, {'sdv_a': {'t2'}}, self.base)
        self.assertTrue(any(x['rule'] in ('uncovered-clause','ghost-test') and x['clause']=='AK-F-001' for x in f))

    def test_same_name_other_target_does_not_cover(self):
        # sdv_a.rs 标注 t1，但 t1 只存在于 sdv_b 目标 -> 不算覆盖
        cov = {'AK-F-001': [('sdv_a.rs','t1')], 'AK-F-002': [('sdv_a.rs','t2')]}
        per_target = {'sdv_a': {'t2'}, 'sdv_b': {'t1'}}
        f = st.check(self.clauses, cov, per_target, self.base)
        self.assertTrue(any(x['clause']=='AK-F-001' and x['rule'] in ('uncovered-clause','ghost-test') for x in f))

if __name__ == '__main__':
    unittest.main()
