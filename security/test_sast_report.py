import unittest
from check_sast_report import verdict

class ReportGate(unittest.TestCase):
    def setUp(self):
        self.expected={'crates/a.rs','scripts/b.py'}
        self.report={'paths':{'scanned':['/src/crates/a.rs','./scripts/b.py']},'results':[],'errors':[]}
    def test_exact_coverage(self): self.assertTrue(verdict(self.expected,self.report,0)['pass'])
    def test_missing_coverage(self):
        self.report['paths']['scanned'].pop(); self.assertFalse(verdict(self.expected,self.report,0)['pass'])
    def test_finding_fails_even_zero_exit(self):
        self.report['results'].append({'secret':'not emitted'}); r=verdict(self.expected,self.report,0)
        self.assertFalse(r['pass']); self.assertEqual(r['finding_count'],1); self.assertNotIn('secret',str(r))
    def test_scan_error_fails_even_zero_exit(self):
        self.report['errors'].append({'detail':'private-like value'});self.assertFalse(verdict(self.expected,self.report,0)['pass'])
    def test_nonzero_exit_fails(self): self.assertFalse(verdict(self.expected,self.report,2)['pass'])
    def test_absent_report_rejected(self):
        with self.assertRaises(ValueError): verdict(self.expected,{},0)
    def test_invalid_path_rejected(self):
        self.report['paths']['scanned'].append('../../invalid.rs')
        with self.assertRaises(ValueError): verdict(self.expected,self.report,0)
    def test_no_language_coverage_rejected(self):
        with self.assertRaises(ValueError): verdict({'crates/a.rs'},self.report,0)
    def test_duplicate_path_no_overcount(self):
        self.report['paths']['scanned'].append('/src/crates/a.rs');r=verdict(self.expected,self.report,0)
        self.assertEqual(r['coverage']['.rs']['scanned'],1)

if __name__=='__main__': unittest.main()
