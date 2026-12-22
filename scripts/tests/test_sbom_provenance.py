import importlib.util, tempfile, unittest
from pathlib import Path
spec = importlib.util.spec_from_file_location('sbom', 'scripts/check_sbom_provenance.py')
sb = importlib.util.module_from_spec(spec); spec.loader.exec_module(sb)

class Sbom(unittest.TestCase):
    def test_workspace_member_traced(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d)/'x.toml'
            p.write_text('[sources]\nagent_core="git+ssh://g#abc"\nenterprise_plugins="git+ssh://e#def"\n'
                         '[[plugins]]\nplugin_id="a"\nimplementation="pkg-a"\n', encoding='utf-8')
            f, sbom = sb.check_product(p, {'pkg-a': 'crates/a'}, {})
            self.assertEqual(f, [])
            self.assertEqual(sbom[0]['source'], 'agent_core')

    def test_untraced_package_blocks(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d)/'x.toml'
            p.write_text('[sources]\nagent_core="git+ssh://g#abc"\nenterprise_plugins="git+ssh://e#def"\n'
                         '[[plugins]]\nplugin_id="a"\nimplementation="ghost"\n', encoding='utf-8')
            f, _ = sb.check_product(p, {}, {})
            self.assertTrue(any('not traced' in x for x in f))

    def test_undeclared_git_source_blocks(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d)/'x.toml'
            p.write_text('[sources]\nagent_core="git+ssh://g#abc"\nenterprise_plugins="git+ssh://e#def"\n'
                         '[[plugins]]\nplugin_id="a"\nimplementation="pkg-a"\n', encoding='utf-8')
            f, _ = sb.check_product(p, {}, {'pkg-a': ['git+ssh://other#zzz']})
            self.assertTrue(any('does not exactly match' in x for x in f))

    def test_declared_enterprise_source_traced(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d)/'x.toml'
            p.write_text('[sources]\nagent_core="git+ssh://g#abc"\nenterprise_plugins="git+ssh://e#def"\n'
                         '[[plugins]]\nplugin_id="a"\nimplementation="pkg-a"\n', encoding='utf-8')
            f, sbom = sb.check_product(p, {}, {'pkg-a': ['git+ssh://e#def']})
            self.assertEqual(f, [])

    def test_same_repo_different_commit_blocks(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d)/'x.toml'
            p.write_text('[sources]\nagent_core="git+ssh://g#abc"\nenterprise_plugins="git+ssh://e#def"\n'
                         '[[plugins]]\nplugin_id="a"\nimplementation="pkg-a"\n', encoding='utf-8')
            f, _ = sb.check_product(p, {}, {'pkg-a': ['git+ssh://e#999']})
            self.assertTrue(any('does not exactly match' in x for x in f))

    def test_similar_repo_name_blocks(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d)/'x.toml'
            p.write_text('[sources]\nagent_core="git+ssh://g#abc"\nenterprise_plugins="git+ssh://e#def"\n'
                         '[[plugins]]\nplugin_id="a"\nimplementation="pkg-a"\n', encoding='utf-8')
            f, _ = sb.check_product(p, {}, {'pkg-a': ['git+ssh://e.copy#def']})
            self.assertTrue(any('does not exactly match' in x for x in f))

    def test_git_suffix_normalized(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d)/'x.toml'
            p.write_text('[sources]\nagent_core="git+ssh://g#abc"\nenterprise_plugins="git+ssh://e.git#def"\n'
                         '[[plugins]]\nplugin_id="a"\nimplementation="pkg-a"\n', encoding='utf-8')
            f, _ = sb.check_product(p, {}, {'pkg-a': ['git+ssh://e#def']})
            self.assertEqual(f, [])

if __name__ == '__main__':
    unittest.main()
