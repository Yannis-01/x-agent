import importlib.util, os, tempfile, unittest
from pathlib import Path
spec = importlib.util.spec_from_file_location('da', 'scripts/check_design_authority.py')
da = importlib.util.module_from_spec(spec); spec.loader.exec_module(da)

class DesignAuthority(unittest.TestCase):
    def test_missing_page_blocks(self):
        with tempfile.TemporaryDirectory() as d:
            f = da.check(Path(d))
            self.assertTrue(any(x['rule'] == 'design-page-missing' for x in f))

    def test_missing_clause_blocks(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            for page, _ in da.DESIGN_PAGES:
                p = root/page
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text('placeholder', encoding='utf-8')
            f = da.check(root)
            self.assertTrue(any(x['rule'] == 'design-clause-missing' for x in f))

    def test_complete_pages_pass(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            for page, needles in da.DESIGN_PAGES:
                p = root/page
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(' '.join(needles), encoding='utf-8')
            self.assertEqual(da.check(root), [])

if __name__ == '__main__':
    unittest.main()
