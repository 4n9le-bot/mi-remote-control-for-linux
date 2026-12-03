import hashlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
import generate_logical_keys

FIXTURE = Path(__file__).parent / "fixtures/input-event-codes.fixture.h"

class GeneratorTests(unittest.TestCase):
    def test_provenance_and_exclusions_are_deterministic(self):
        text, keys = generate_logical_keys.parse(FIXTURE)
        digest = hashlib.sha256(text.encode()).hexdigest()
        self.assertEqual(digest, hashlib.sha256(FIXTURE.read_bytes()).hexdigest())
        self.assertEqual(keys, ["KEY_ESC", "KEY_POWER"])
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "generated.rs"
            subprocess.run(
                [
                    sys.executable,
                    str(Path(__file__).parent / "generate_logical_keys.py"),
                    str(FIXTURE),
                    str(output),
                    "--linux-tag",
                    "v6.16",
                    "--source-url",
                    "https://example.invalid/pinned.h",
                ],
                check=True,
            )
            generated = output.read_text()
            self.assertIn("Linux v6.16: https://example.invalid/pinned.h", generated)
            self.assertIn(f"SHA-256: {digest}", generated)
            self.assertIn("GPL-2.0-only WITH Linux-syscall-note", generated)
            self.assertNotIn('KEY_RESERVED', generated)
            self.assertNotIn('KEY_UNKNOWN', generated)
            self.assertNotIn('KEY_MAX', generated)

if __name__ == "__main__":
    unittest.main()
