import importlib.util, tempfile, unittest
from pathlib import Path
spec = importlib.util.spec_from_file_location('cohesion', 'scripts/analyze_cohesion.py')
co = importlib.util.module_from_spec(spec); spec.loader.exec_module(co)

def make_crate(directory, name, files):
    crate = Path(directory)/name
    (crate/'src').mkdir(parents=True)
    (crate/'Cargo.toml').write_text('[package]\nname="x"\nversion="0.1.0"\n', encoding='utf-8')
    for rel, text in files.items():
        p = crate/'src'/rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding='utf-8')
    return crate

class Cohesion(unittest.TestCase):
    def test_connected_modules_one_island(self):
        with tempfile.TemporaryDirectory() as d:
            crate = make_crate(d, 'c', {
                'lib.rs': 'mod a;\nmod b;\npub use a::Core;\n',
                'a.rs': 'pub struct Core;\n',
                'b.rs': 'use crate::a::Core;\nfn f(_: Core) {}\n',
            })
            r = co.analyze_crate(crate)
            self.assertEqual(r['islands'], 1)

    def test_disconnected_modules_two_islands(self):
        with tempfile.TemporaryDirectory() as d:
            crate = make_crate(d, 'c', {
                'lib.rs': 'mod a;\nmod b;\n',
                'a.rs': 'pub struct A;\n',
                'b.rs': 'pub struct B;\n',
            })
            r = co.analyze_crate(crate)
            self.assertEqual(r['islands'], 2)

    def test_root_reexport_mediation_connects(self):
        with tempfile.TemporaryDirectory() as d:
            crate = make_crate(d, 'c', {
                'lib.rs': 'mod a;\nmod b;\npub use a::*;\n',
                'a.rs': 'pub struct Shared;\n',
                'b.rs': 'use crate::Shared;\nfn f(_: Shared) {}\n',
            })
            r = co.analyze_crate(crate)
            self.assertEqual(r['islands'], 1)

    def test_test_modules_excluded(self):
        with tempfile.TemporaryDirectory() as d:
            crate = make_crate(d, 'c', {
                'lib.rs': 'mod a;\n#[cfg(test)]\nmod tests;\n',
                'a.rs': 'pub struct A;\n',
                'tests.rs': 'pub struct T;\n',
            })
            r = co.analyze_crate(crate)
            self.assertEqual(r['islands'], 1)
            self.assertNotIn('tests', r['modules'])

if __name__ == '__main__':
    unittest.main()
