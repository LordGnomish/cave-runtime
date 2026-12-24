"""What the scripts say and look for after paths of one computer went out."""
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]


class Hints(unittest.TestCase):
    def test_every_setting_of_the_template_is_named_where_it_is_copied(self):
        template = (REPO / "scripts/com.cave.runtime.plist.template").read_text()
        script = (REPO / "scripts/cave-runtime-rebuild-restart.sh").read_text()
        hint = script[script.index("com.cave.runtime.plist.template"):][:300]
        body = template[template.index("<dict>"):]
        for name in set(re.findall(r"\$([A-Z_]+)", body)):
            self.assertIn(name, hint.split("launchctl")[0].split("then edit")[1], name)

    @unittest.skipUnless(shutil.which("rg"), "the script needs ripgrep")
    def test_each_address_of_authors_is_looked_for(self):
        script = (REPO / "scripts/oss-hijyen-prep.sh").read_text()
        step = re.search(r"^AUTHOR_MAILS=.*?^EMAIL_HITS=.*?tr -d ' '\)$", script, re.M | re.S)[0]
        with tempfile.TemporaryDirectory() as folder:
            (Path(folder) / "AUTHORS").write_text("- A <a@example.org>\n- B <b@example.org>\n")
            (Path(folder) / "page.md").write_text("write to b@example.org\n")
            said = subprocess.run(["bash", "-c", f'{step}\necho "$EMAIL_HITS"'], cwd=folder, capture_output=True, text=True, stdin=subprocess.DEVNULL)
        self.assertEqual(said.stdout.strip(), "1", said.stderr)


if __name__ == "__main__":
    unittest.main()
