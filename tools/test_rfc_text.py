# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tests for tools/rfc-text: an RFC's text is written only when its hash is
the one given, and a file that already holds it is kept. Nothing is fetched:
each test gives the tool its own fetch."""
import contextlib
import hashlib
import io
import os
import tempfile
import unittest

from tool_testing import load

rfc_text = load("rfc-text")

TEXT = b"Request for Comments: 0\n\n   x = 00\n"
HASH = hashlib.sha256(TEXT).hexdigest()


def run(args, fetch):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        status = rfc_text.main(args, fetch=fetch)
    return status, out.getvalue(), err.getvalue()


def never(url):
    raise AssertionError(f"fetched {url}")


class RfcText(unittest.TestCase):
    def test_the_text_is_fetched_from_the_rfc_editor_and_written(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = os.path.join(tmp, "rfc", "rfc6979.txt")
            asked = []
            status, said, err = run(["--rfc", "6979", "--sha256", HASH.upper(), "--out", out],
                                    lambda url: asked.append(url) or TEXT)
            self.assertEqual(status, 0, err)
            self.assertEqual(asked, ["https://www.rfc-editor.org/rfc/rfc6979.txt"])
            with open(out, "rb") as handle:
                self.assertEqual(handle.read(), TEXT)
            self.assertIn("fetched RFC 6979", said)
            self.assertEqual(os.listdir(os.path.dirname(out)), ["rfc6979.txt"])

    def test_a_file_that_holds_the_text_is_kept_and_nothing_fetched(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = os.path.join(tmp, "rfc6979.txt")
            with open(out, "wb") as handle:
                handle.write(TEXT)
            status, said, err = run(["--rfc", "6979", "--sha256", HASH, "--out", out], never)
            self.assertEqual(status, 0, err)
            self.assertIn("kept", said)

    def test_another_text_is_refused_and_nothing_written(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = os.path.join(tmp, "rfc6979.txt")
            status, _, err = run(["--rfc", "6979", "--sha256", HASH, "--out", out], lambda url: TEXT + b"!")
            self.assertEqual(status, 1)
            self.assertIn("nothing written", err)
            self.assertEqual(os.listdir(tmp), [])

    def test_a_file_that_holds_something_else_is_replaced_only_by_the_text(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = os.path.join(tmp, "rfc6979.txt")
            with open(out, "wb") as handle:
                handle.write(b"stale")
            status, _, _ = run(["--rfc", "6979", "--sha256", HASH, "--out", out], lambda url: b"wrong")
            self.assertEqual(status, 1)
            with open(out, "rb") as handle:
                self.assertEqual(handle.read(), b"stale")
            status, _, err = run(["--rfc", "6979", "--sha256", HASH, "--out", out], lambda url: TEXT)
            self.assertEqual(status, 0, err)
            with open(out, "rb") as handle:
                self.assertEqual(handle.read(), TEXT)

    def test_a_fetch_that_fails_is_a_failure_that_says_so(self):
        def offline(url):
            raise OSError("no route to host")
        with tempfile.TemporaryDirectory() as tmp:
            status, _, err = run(["--rfc", "6979", "--sha256", HASH, "--out", os.path.join(tmp, "x")], offline)
            self.assertEqual(status, 1)
            self.assertIn("cannot fetch https://www.rfc-editor.org/rfc/rfc6979.txt: no route to host", err)

    def test_a_hash_that_is_no_hash_is_a_usage_error(self):
        with self.assertRaises(SystemExit) as raised, contextlib.redirect_stderr(io.StringIO()):
            rfc_text.main(["--rfc", "6979", "--sha256", "abc", "--out", "x"], fetch=never)
        self.assertEqual(raised.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
