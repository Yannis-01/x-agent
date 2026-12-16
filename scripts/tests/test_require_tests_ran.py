import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from require_tests_ran import executed_tests, main  # noqa: E402


def printing(text, code=0):
    return [sys.executable, "-c", f"import sys; print({text!r}); sys.exit({code})"]


class RequireTestsRanTests(unittest.TestCase):
    def test_counts_passed_and_failed_tests_across_binaries(self):
        output = (
            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out\n"
        )
        self.assertEqual(1, executed_tests(output))

    def test_rejects_a_filter_that_matched_nothing(self):
        self.assertEqual(1, main(printing("test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out")))

    def test_accepts_a_filter_that_ran_a_test(self):
        self.assertEqual(0, main(printing("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out")))

    def test_keeps_the_exit_code_of_a_failing_command(self):
        self.assertEqual(101, main(printing("test result: FAILED. 0 passed; 1 failed;", 101)))


if __name__ == "__main__":
    unittest.main()
