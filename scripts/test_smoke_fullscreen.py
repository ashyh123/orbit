"""Unit tests for smoke_test.wait_for_chrome_inset_viewport."""

import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).parent))

import smoke_test as smoke  # noqa: E402


class FakePage:
    def __init__(self, samples):
        self.samples = list(samples)
        self.calls = 0

    def peek(self, _expression):
        idx = min(self.calls, len(self.samples) - 1)
        self.calls += 1
        return self.samples[idx]


class ChromeInsetViewportTests(unittest.TestCase):
    def test_waits_for_transient_full_window_to_settle(self):
        page = FakePage([
            [1280, 803, 1280, 803],
            [1280, 803, 1280, 803],
            [1050, 745, 1280, 803],
            [1050, 745, 1280, 803],
        ])
        result = smoke.wait_for_chrome_inset_viewport(page, timeout=0.5, interval=0.0)
        self.assertEqual(result, (1050, 745))
        self.assertEqual(page.calls, 4)

    def test_waits_through_mid_resize_until_two_matching_polls(self):
        page = FakePage([
            [1276, 803, 1280, 803],
            [1050, 745, 1280, 803],
            [1050, 745, 1280, 803],
        ])
        result = smoke.wait_for_chrome_inset_viewport(page, timeout=0.5, interval=0.0)
        self.assertEqual(result, (1050, 745))
        self.assertEqual(page.calls, 3)

    def test_raises_when_viewport_never_shows_chrome_inset(self):
        page = FakePage([[1280, 803, 1280, 803]])
        with self.assertRaises(smoke.Failed) as err:
            smoke.wait_for_chrome_inset_viewport(page, timeout=0.05, interval=0.01)
        self.assertIn("[1280, 803, 1280, 803]", str(err.exception))


if __name__ == "__main__":
    unittest.main()
