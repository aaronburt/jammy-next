import tempfile
import unittest
from pathlib import Path
from unittest import mock

from sidecar import packages


class ParseTests(unittest.TestCase):
    def test_apt_install_and_remove(self):
        self.assertEqual(packages.parse_apt(["install", "-y", "cowsay", "sl=5.02-1", "libfoo:amd64"]), ("add", ["cowsay", "sl=5.02-1", "libfoo:amd64"]))
        self.assertEqual(packages.parse_apt(["-o", "Dpkg::Options::=--force-confold", "install", "-y", "jq"]), ("add", ["jq"]))
        self.assertEqual(packages.parse_apt(["purge", "-y", "cowsay"]), ("remove", ["cowsay"]))
        self.assertEqual(packages.parse_apt(["install", "./local.deb", "/tmp/x.deb", "foo-", "bar"]), ("add", ["bar"]))

    def test_apt_ignores_other_commands_and_dry_runs(self):
        self.assertEqual(packages.parse_apt(["update"]), ("", []))
        self.assertEqual(packages.parse_apt(["list", "--installed"]), ("", []))
        self.assertEqual(packages.parse_apt(["install", "-s", "cowsay"]), ("", []))
        self.assertEqual(packages.parse_apt(["install", "--download-only", "cowsay"]), ("", []))

    def test_pip(self):
        self.assertEqual(packages.parse_pip(["install", "-q", "requests>=2", "Rich[jupyter]", "--index-url", "https://x/simple"]), ("add", ["requests>=2", "Rich[jupyter]"]))
        self.assertEqual(packages.parse_pip(["install", "-U", "pip", "httpx"]), ("add", ["httpx"]))
        self.assertEqual(packages.parse_pip(["install", "-r", "requirements.txt", "-e", ".", "./pkg", "x.whl"]), ("add", []))
        self.assertEqual(packages.parse_pip(["install", "git+https://github.com/a/b"]), ("add", []))
        self.assertEqual(packages.parse_pip(["install", "b @ git+https://github.com/a/b"]), ("add", ["b @ git+https://github.com/a/b"]))
        self.assertEqual(packages.parse_pip(["uninstall", "-y", "httpx"]), ("remove", ["httpx"]))

    def test_pip_installs_outside_the_venv_are_not_recorded(self):
        self.assertEqual(packages.parse_pip(["install", "--target", "/tmp/x", "httpx"]), ("", []))
        self.assertEqual(packages.parse_pip(["install", "--prefix=/tmp/x", "httpx"]), ("", []))
        self.assertEqual(packages.parse_pip(["install", "--dry-run", "httpx"]), ("", []))
        self.assertEqual(packages.parse_pip(["download", "httpx"]), ("", []))


class ListTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.state = Path(self.dir.name) / ".jammy"
        patcher = mock.patch.object(packages, "STATE_DIR", self.state)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.dir.cleanup)

    def test_record_adds_replaces_and_removes(self):
        packages.main(["record", "apt-get", "install", "-y", "cowsay", "sl"])
        packages.main(["record", "apt", "install", "cowsay=3.03"])
        self.assertEqual(packages.read_list(self.state / packages.APT_LIST), ["sl", "cowsay=3.03"])
        packages.main(["record", "apt", "remove", "-y", "cowsay"])
        self.assertEqual(packages.read_list(self.state / packages.APT_LIST), ["sl"])
        self.assertTrue((self.state / packages.APT_LIST).read_text().startswith("# apt packages"))

        packages.main(["record", "pip", "install", "Foo_Bar==1.0"])
        packages.main(["record", "pip3", "install", "foo-bar>=2"])
        self.assertEqual(packages.read_list(self.state / packages.PIP_LIST), ["foo-bar>=2"])
        packages.main(["record", "pip", "uninstall", "-y", "FOO.bar"])
        self.assertEqual(packages.read_list(self.state / packages.PIP_LIST), [])

    def test_nothing_recorded_leaves_no_file(self):
        packages.main(["record", "apt-get", "update"])
        packages.main(["record", "pip", "list"])
        self.assertFalse(self.state.exists())

    def test_restore_installs_only_missing_packages(self):
        self.state.mkdir()
        (self.state / packages.APT_LIST).write_text("# header\ncowsay\nsl=5.02-1\nlibfoo:amd64\n")
        (self.state / packages.PIP_LIST).write_text("rich\nFoo_Bar>=2\n")
        calls = []

        def run(command, **_):
            calls.append(command)
            return mock.Mock(returncode=0)

        with mock.patch.object(packages, "installed_apt", return_value={"sl", "libfoo"}), \
                mock.patch.object(packages, "installed_pip", return_value={"foo-bar"}), \
                mock.patch.object(packages.subprocess, "run", side_effect=run), \
                mock.patch.object(packages.os, "geteuid", return_value=1000):
            packages.restore()
        self.assertEqual(calls, [
            ["sudo", "-n", packages.APT, "update", "-qq"],
            ["sudo", "-n", packages.APT, "install", "-y", "-q", "cowsay"],
            [packages.VENV_PYTHON, "-m", "pip", "install", "-q", "--no-input", "rich"],
        ])

    def test_restore_with_nothing_missing_runs_nothing(self):
        self.state.mkdir()
        (self.state / packages.APT_LIST).write_text("cowsay\n")
        with mock.patch.object(packages, "installed_apt", return_value={"cowsay"}), \
                mock.patch.object(packages, "installed_pip", return_value=set()), \
                mock.patch.object(packages.subprocess, "run") as run:
            packages.restore()
        run.assert_not_called()

    def test_one_bad_package_does_not_block_the_rest(self):
        results = iter([1, 0, 1])
        calls = []

        def run(command, **_):
            calls.append(command[-1])
            return mock.Mock(returncode=next(results))

        with mock.patch.object(packages.subprocess, "run", side_effect=run):
            packages.install_each(["apt-get", "install", "-y"], ["good", "gone"])
        self.assertEqual(calls, ["gone", "good", "gone"])


if __name__ == "__main__":
    unittest.main()
